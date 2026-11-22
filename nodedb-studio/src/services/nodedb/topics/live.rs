//! Topic tests against a live NodeDB 0.6.2 server: see `service::live`.
//! Objects are named `studio_probe_s_*`.

use sonic_rs::JsonValueTrait;

use crate::models::topics::{NewTopic, PublishDraft};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::{live, to_table};
use crate::services::topic_data::TopicData;

const TOPIC: &str = "studio_probe_s_t1";
const GROUP: &str = "studio_probe_s_tg";

async fn quietly(svc: &NodeDbConnectionService, sqls: &[&str]) {
    let client = svc.client(None).expect("a session");
    for sql in sqls {
        let _ = client.query(sql).await;
    }
}

fn form(name: &str, partitions: &str, days: &str) -> NewTopic {
    NewTopic {
        name: name.into(),
        partitions: partitions.into(),
        retention_days: days.into(),
    }
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.6.2 server: see `live`"]
async fn live_topics_create_publish_and_read_back() {
    const STREAM: &str = "studio_probe_s_tclash";
    let svc = live().await;
    quietly(
        &svc,
        &[
            &format!("DROP TOPIC {TOPIC}"),
            "CREATE COLLECTION studio_probe_s_src",
            &format!("DROP CHANGE STREAM {STREAM}"),
            &format!("CREATE CHANGE STREAM {STREAM} ON studio_probe_s_src"),
        ],
    )
    .await;

    let created = svc
        .create_topic(&form(TOPIC, "1", "3"))
        .await
        .expect("creates");
    assert_eq!(created.retention_secs, 3 * 86_400);
    assert_eq!(created.retention_label(), "3 days");
    assert_eq!(
        (created.partitions, created.created, created.replicated_to),
        (None, None, None)
    );
    let names: Vec<String> = svc
        .topics()
        .await
        .expect("lists")
        .into_iter()
        .map(|t| t.name)
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "sorted by name");
    assert!(names.iter().any(|n| n == TOPIC));
    assert!(
        svc.consumer_groups(&format!("default.{TOPIC}"))
            .await
            .expect("groups")
            .is_empty()
    );

    for (bad, why) in [
        (form(TOPIC, "1", "3"), "a duplicate"),
        (form("studio_probe_s_t3", "3", "3"), "three partitions"),
        (form(STREAM, "1", "3"), "a change stream's name"),
    ] {
        assert!(svc.create_topic(&bad).await.is_err(), "{why}");
    }
    assert!(
        !svc.topics()
            .await
            .expect("lists")
            .iter()
            .any(|t| t.name == "studio_probe_s_t3" || t.name == STREAM)
    );

    // A value with a quote, a newline and non-ASCII text arrives intact.
    let value = "{\n  \"note\": \"it's ok\",\n  \"city\": \"Kraków\"\n}";
    quietly(
        &svc,
        &[&format!("CREATE CONSUMER GROUP {GROUP} ON {TOPIC}")],
    )
    .await;
    let draft = PublishDraft {
        partition: None,
        key: String::new(),
        value: value.into(),
    };
    let sent = svc
        .publish_message(&format!("default.{TOPIC}"), &draft)
        .await
        .expect("publishes");
    assert_eq!(
        (sent.partition, sent.offset, sent.timestamp),
        (None, None, None)
    );
    let keyed = PublishDraft {
        key: "k".into(),
        ..draft.clone()
    };
    assert!(matches!(
        svc.publish_message(&format!("default.{TOPIC}"), &keyed)
            .await,
        Err(StudioError::Refused { .. })
    ));

    let groups = svc
        .consumer_groups(&format!("default.{TOPIC}"))
        .await
        .expect("groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(
        (groups[0].name.as_str(), groups[0].offsets.clone()),
        (GROUP, None)
    );

    let client = svc.client(None).expect("a session");
    let mut stored = None;
    for _ in 0..40 {
        let rows = to_table(
            &client
                .query(&format!(
                    "SELECT * FROM TOPIC {TOPIC} CONSUMER GROUP {GROUP} LIMIT 10"
                ))
                .await
                .expect("reads"),
        );
        let col = rows.columns.iter().position(|c| c == "new_value");
        stored = col.and_then(|i| rows.rows.first().map(|r| r[i].clone()));
        if stored.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let stored = stored.expect("the message arrives");
    let v: sonic_rs::Value = sonic_rs::from_str(&stored).expect("json");
    assert_eq!(v["note"].as_str(), Some("it's ok"), "{stored}");
    assert_eq!(v["city"].as_str(), Some("Kraków"), "{stored}");

    quietly(
        &svc,
        &[
            &format!("DROP TOPIC {TOPIC}"),
            &format!("DROP CHANGE STREAM {STREAM}"),
        ],
    )
    .await;
}
