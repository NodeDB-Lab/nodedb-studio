//! Topic results as Studio's topic models. No network.

use crate::models::topics::{ConsumerGroup, Topic};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;

/// `SHOW TOPICS` of `database`, sorted by name: the server lists them in
/// no order.
pub(in crate::services::nodedb) fn topics(
    table: &Table,
    database: &str,
) -> Result<Vec<Topic>, StudioError> {
    let mut out = decode_rows(
        table,
        &["name", "retention_secs", "buffered_events", "owner"],
        |r| {
            let name = r.field("name")?.to_string();
            let secs = r.field("retention_secs")?;
            Ok(Topic {
                // The database rides in the id: see `tail::scoped`.
                id: format!("{database}.{name}"),
                name,
                partitions: None,
                retention_secs: secs.parse().map_err(|_| StudioError::MalformedRows {
                    reason: format!("retention_secs `{secs}` is not a whole number"),
                })?,
                created: None,
                replicated_to: None,
                dead_letter: None,
            })
        },
    )?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// `SHOW CONSUMER GROUPS ON <topic>`, sorted by name. A topic's groups
/// belong to `topic:<name>`. A row of another stream (a change stream of
/// the same name and no topic) is refused.
pub(in crate::services::nodedb) fn groups(
    table: &Table,
    topic: &str,
) -> Result<Vec<ConsumerGroup>, StudioError> {
    let owner = format!("topic:{topic}");
    let mut out = decode_rows(
        table,
        &["group_name", "stream", "committed_partitions", "owner"],
        |r| {
            let stream = r.field("stream")?;
            if stream != owner {
                return Err(StudioError::Refused {
                    reason: format!(
                        "The server answered for `{stream}`, not the topic `{topic}`. Refresh the topic list."
                    ),
                });
            }
            let name = r.field("group_name")?.to_string();
            Ok(ConsumerGroup {
                id: name.clone(),
                name,
                topic: topic.to_string(),
                offsets: None,
            })
        },
    )?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(cols: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    #[test]
    fn topics_report_retention_and_nothing_the_server_does_not() {
        let cols = ["name", "retention_secs", "buffered_events", "owner"];
        let t = table(
            &cols,
            &[&["t2", "7200", "3", "n"], &["t1", "259200", "0", "n"]],
        );
        let out = topics(&t, "default").expect("decodes");
        assert_eq!(out[0].name, "t1");
        assert_eq!(out[0].id, "default.t1", "the id names its database");
        assert_eq!(out[0].retention_label(), "3 days");
        assert_eq!(out[1].retention_secs, 7200);
        assert!(
            out.iter().all(|t| t.partitions.is_none()
                && t.created.is_none()
                && t.replicated_to.is_none())
        );
        assert!(topics(&table(&cols, &[&["t", "soon", "0", "n"]]), "d").is_err());
        assert!(topics(&table(&["setting"], &[&[""]]), "d").is_err());
    }

    #[test]
    fn groups_belong_to_the_topic_and_report_no_offsets() {
        let cols = ["group_name", "stream", "committed_partitions", "owner"];
        let t = table(
            &cols,
            &[&["b", "topic:t1", "1", "n"], &["a", "topic:t1", "0", "n"]],
        );
        let out = groups(&t, "t1").expect("decodes");
        assert_eq!(out[0].name, "a");
        assert_eq!(out[0].offsets, None);
        let stream = table(&cols, &[&["a", "t1", "0", "n"]]);
        assert!(matches!(
            groups(&stream, "t1"),
            Err(StudioError::Refused { .. })
        ));
    }
}
