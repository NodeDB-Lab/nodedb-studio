//! `TopicData` for the client-backed backend.

use async_trait::async_trait;

use crate::models::topics::{
    ConsumerGroup, MessageRange, NewTopic, PublishDraft, ResetPreview, ResetScope, ResetTarget,
    Topic, TopicMessage,
};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::feeds::tail::{not_applied, scoped};
use crate::services::nodedb::feeds::write::names;
use crate::services::nodedb::sql::{ident, literal};
use crate::services::nodedb::topics::decode;
use crate::services::topic_data::TopicData;

fn no_source(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!(
            "{what}: a NodeDB 0.7.2 topic has one partition, and no statement reads a range of it or a group's committed offset."
        ),
    }
}

fn refused(reason: &str) -> StudioError {
    StudioError::Refused {
        reason: reason.to_string(),
    }
}

/// `CREATE TOPIC` for a form the server applies as written: one partition
/// and a whole number of days. The server reads `'7d'` as one hour, so
/// Studio writes `'<n> days'`.
fn create_statement(form: &NewTopic) -> Result<String, StudioError> {
    let name = ident(form.name.trim(), "topic")?;
    if form.partitions_value() != Some(1) {
        return Err(refused(
            "A NodeDB 0.7.2 topic has exactly one partition. Set partitions to 1.",
        ));
    }
    let days = form
        .retention_value()
        .ok_or_else(|| refused("Enter a retention of 1 to 365 days."))?;
    // The RETENTION parser (`topic/create.rs`) reads up to the next `'` and
    // undoes no doubling. `<n> days` holds no quote, so none is doubled.
    Ok(format!(
        "CREATE TOPIC {name} WITH (RETENTION = {})",
        literal(&format!("{days} days"))
    ))
}

/// `PUBLISH` of a JSON value. The server takes no key and no partition.
fn publish_statement(topic: &str, draft: &PublishDraft) -> Result<String, StudioError> {
    let topic = ident(topic, "topic")?;
    if draft.partition.is_some() || !draft.key.trim().is_empty() {
        return Err(refused(
            "A NodeDB 0.7.2 topic has one partition and no message key. Clear the partition and the key.",
        ));
    }
    if let Some(reason) = draft.value_issue() {
        return Err(StudioError::Rejected { reason });
    }
    // The PUBLISH parser turns `''` back into `'` (live: a value with a
    // quote reads back intact).
    Ok(format!("PUBLISH TO {topic} {}", literal(&draft.value)))
}

#[async_trait(?Send)]
impl TopicData for NodeDbConnectionService {
    async fn topics(&self) -> Result<Vec<Topic>, StudioError> {
        let database = self
            .session
            .borrow()
            .as_ref()
            .map(|s| s.database.clone())
            .ok_or(StudioError::NotConnected)?;
        decode::topics(&self.table("SHOW TOPICS").await?, &database)
    }

    async fn consumer_groups(&self, topic: &str) -> Result<Vec<ConsumerGroup>, StudioError> {
        let name = self.listed(topic, "topic")?;
        let table = self
            .table(&format!("SHOW CONSUMER GROUPS ON {name}"))
            .await?;
        decode::groups(&table, name)
    }

    async fn topic_messages(
        &self,
        _topic: &str,
        _partition: u32,
        _from: u64,
        _to: u64,
    ) -> Result<MessageRange, StudioError> {
        Err(no_source("Reading a range of a topic's messages"))
    }

    /// Create the topic, then read it back and return what the server holds.
    async fn create_topic(&self, form: &NewTopic) -> Result<Topic, StudioError> {
        let _write = self.outside_tx()?;
        self.limited(async {
            let (client, database) = self.here()?;
            let statement = create_statement(form)?;
            let name = form.name.trim();
            if names(&client, "SHOW CHANGE STREAMS")
                .await?
                .iter()
                .any(|n| n == name)
            {
                return Err(refused(&format!(
                    "A change feed is named `{name}`. NodeDB would send its consumer-group statements to the topic, so Studio does not give a topic the same name."
                )));
            }
            client.query(&statement).await?;
            let stored = decode::topics(&table(&client, "SHOW TOPICS").await?, &database)?
                .into_iter()
                .find(|t| t.name == name)
                .ok_or_else(|| not_applied(&format!("CREATE TOPIC {name}")))?;
            if Some(stored.retention_secs) != form.retention_secs() {
                return Err(not_applied(&format!(
                    "the retention of topic {name} (it keeps messages for {})",
                    stored.retention_label()
                )));
            }
            Ok(stored)
        })
        .await
    }

    /// Publish the message. The server answers with no offset, partition
    /// or time, so the returned message reports none of them.
    async fn publish_message(
        &self,
        topic: &str,
        draft: &PublishDraft,
    ) -> Result<TopicMessage, StudioError> {
        let _write = self.outside_tx()?;
        self.limited(async {
            let (client, database) = self.here()?;
            let name = scoped(topic, &database, "topic")?;
            client.query(&publish_statement(name, draft)?).await?;
            Ok(TopicMessage {
                partition: None,
                offset: None,
                timestamp: None,
                key: String::new(),
                value: draft.value.clone(),
            })
        })
        .await
    }

    async fn preview_offset_reset(
        &self,
        _group: &str,
        _scope: ResetScope,
        _target: ResetTarget,
    ) -> Result<ResetPreview, StudioError> {
        Err(no_source("Previewing an offset reset"))
    }

    /// A forward commit beyond the tail skips future events, and a reset to
    /// the start drops the group. Neither can be previewed, so Studio does
    /// not reset.
    async fn apply_offset_reset(
        &self,
        _group: &str,
        _scope: ResetScope,
        _target: ResetTarget,
    ) -> Result<ConsumerGroup, StudioError> {
        Err(no_source("Resetting a group's offsets"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(name: &str, partitions: &str, days: &str) -> NewTopic {
        NewTopic {
            name: name.into(),
            partitions: partitions.into(),
            retention_days: days.into(),
        }
    }

    #[test]
    fn a_topic_is_created_with_one_partition_and_whole_days() {
        assert_eq!(
            create_statement(&form("audit_events", "1", "3"))
                .ok()
                .as_deref(),
            Some("CREATE TOPIC audit_events WITH (RETENTION = '3 days')")
        );
        for bad in [
            form("audit_events", "3", "3"),
            form("audit_events", "1", "0"),
            form("Audit", "1", "3"),
            form("a-b", "1", "3"),
        ] {
            assert!(create_statement(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_publish_is_one_escaped_literal_without_key_or_partition() {
        let draft = |partition, key: &str, value: &str| PublishDraft {
            partition,
            key: key.into(),
            value: value.into(),
        };
        assert_eq!(
            publish_statement("t1", &draft(None, "", "{\"a\": \"it's\"}"))
                .ok()
                .as_deref(),
            Some("PUBLISH TO t1 '{\"a\": \"it''s\"}'")
        );
        assert!(matches!(
            publish_statement("t1", &draft(Some(0), "", "{}")),
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            publish_statement("t1", &draft(None, "k", "{}")),
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            publish_statement("t1", &draft(None, "", "{ nope")),
            Err(StudioError::Rejected { .. })
        ));
        assert!(publish_statement("T1", &draft(None, "", "{}")).is_err());
    }

    #[tokio::test]
    async fn what_has_no_source_is_unsupported() {
        let svc = NodeDbConnectionService::default();
        assert!(matches!(
            svc.topic_messages("t", 0, 0, 1).await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.preview_offset_reset("g", ResetScope::AllPartitions, ResetTarget::Latest)
                .await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.apply_offset_reset("g", ResetScope::AllPartitions, ResetTarget::Latest)
                .await,
            Err(StudioError::Unsupported { .. })
        ));
    }
}
