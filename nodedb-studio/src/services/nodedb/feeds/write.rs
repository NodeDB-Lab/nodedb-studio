//! Creating and dropping change streams, and the checks Studio runs first.
//!
//! NodeDB 0.6.2 creates a stream on a collection that does not exist,
//! ignores an unknown `WITH` key, and lets a stream share a topic's name
//! (consumer-group statements on that name then reach the topic). Studio
//! checks each of these itself, and reads the stream back after a write.

use std::rc::Rc;

use nodedb_client::NativeClient;

use crate::models::feeds::draft::{CheckStatus, FeedDraft, FeedPreview, PreviewCheck};
use crate::models::feeds::{ChangeFeed, ChangeOp, DeliveryKind};
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::feeds::decode;
use crate::services::nodedb::feeds::tail::{not_applied, scoped};
use crate::services::nodedb::sql::{ident, literal};

fn check(label: &str, status: CheckStatus, detail: String) -> PreviewCheck {
    PreviewCheck {
        label: label.to_string(),
        status,
        detail,
    }
}

/// Why the server would store `endpoint` as another URL, if it would.
///
/// The WITH parser of `CREATE CHANGE STREAM` (`change_stream/create.rs`,
/// `extract_key_value_pairs`) trims quote characters from both ends of a
/// value and never turns `''` back into `'`. Live: `URL='...?a=''b''z'`
/// posts to `?a=''b''z`, and a URL ending in `"` loses it. So a URL with
/// either character cannot be written as typed.
fn endpoint_issue(endpoint: &str) -> Option<String> {
    (endpoint.contains('\'') || endpoint.contains('"')).then(|| {
        "NodeDB 0.6.2 stores a webhook URL with a ' or \" in it as a different URL. Write ' as %27 and \" as %22.".to_string()
    })
}

/// `CREATE CHANGE STREAM` for a draft the server can apply: its name,
/// collection, operations and, for a webhook, the endpoint.
pub(in crate::services::nodedb) fn create_statement(
    draft: &FeedDraft,
) -> Result<String, StudioError> {
    if draft.settings {
        return Err(StudioError::Refused {
            reason: "NodeDB 0.6.2 cannot set a feed's filter, projection, before image, start position, consumer alias, retries or retention. Studio creates the feed only with its name, source, operations and endpoint.".to_string(),
        });
    }
    let name = ident(draft.name.trim(), "change feed")?;
    let collection = ident(draft.collection(), "collection")?;
    let mut include = Vec::new();
    for op in &draft.operations {
        match op {
            ChangeOp::Insert | ChangeOp::Update | ChangeOp::Delete => include.push(op.label()),
            ChangeOp::Recompute => {
                return Err(StudioError::Refused {
                    reason: "A late-data correction is not an operation a feed captures."
                        .to_string(),
                });
            }
        }
    }
    if include.is_empty() {
        return Err(StudioError::Refused {
            reason: "Select at least one operation.".to_string(),
        });
    }
    // Operation names hold no quote, so `literal` doubles none: the WITH
    // parser would not undo it (see `endpoint_issue`).
    let mut with = vec![format!("INCLUDE={}", literal(&include.join(",")))];
    match draft.delivery {
        DeliveryKind::Webhook => {
            let endpoint = draft.endpoint.trim();
            if let Some(reason) = endpoint_issue(endpoint) {
                return Err(StudioError::Refused { reason });
            }
            // `literal` doubles no quote here: the URL holds none.
            with.push(format!("URL={}", literal(endpoint)));
        }
        DeliveryKind::ClientSubscription => {}
    }
    Ok(format!(
        "CREATE CHANGE STREAM {name} ON {collection} WITH ({})",
        with.join(", ")
    ))
}

/// The names a `SHOW` lists in its `name` column.
pub(in crate::services::nodedb) async fn names(
    client: &NativeClient,
    sql: &str,
) -> Result<Vec<String>, StudioError> {
    decode_rows(&table(client, sql).await?, &["name"], |r| {
        Ok(r.field("name")?.to_string())
    })
}

/// What Studio checks before it creates `draft` in `database`: a free name,
/// and a source collection there. The server checks neither.
async fn stream_checks(
    client: &NativeClient,
    database: &str,
    draft: &FeedDraft,
) -> Result<Vec<PreviewCheck>, StudioError> {
    let name = draft.name.trim();
    let name_check = if names(client, "SHOW CHANGE STREAMS")
        .await?
        .iter()
        .any(|n| n == name)
    {
        check(
            "Name",
            CheckStatus::Fail,
            format!("A change feed named `{name}` exists."),
        )
    } else if names(client, "SHOW TOPICS")
        .await?
        .iter()
        .any(|n| n == name)
    {
        check(
            "Name",
            CheckStatus::Fail,
            format!(
                "A topic is named `{name}`. NodeDB sends consumer-group statements on that name to the topic, so Studio does not give a feed the same name."
            ),
        )
    } else {
        check(
            "Name",
            CheckStatus::Pass,
            format!("Studio checked: no change feed or topic is named `{name}`."),
        )
    };
    let collection = draft.collection();
    let source_check = if draft.database() != database {
        check(
            "Source collection",
            CheckStatus::Fail,
            format!(
                "Studio creates the feed in the connection's database, `{database}`. Switch to `{}` first.",
                draft.database()
            ),
        )
    } else if names(client, "SHOW COLLECTIONS")
        .await?
        .iter()
        .any(|c| c == collection)
    {
        check(
            "Source collection",
            CheckStatus::Pass,
            format!("Studio checked: `{database}` has a collection `{collection}`."),
        )
    } else {
        check(
            "Source collection",
            CheckStatus::Fail,
            format!(
                "`{database}` has no collection `{collection}`. NodeDB creates a feed on it anyway, and the feed captures nothing."
            ),
        )
    };
    let mut checks = vec![name_check, source_check];
    if draft.delivery == DeliveryKind::Webhook
        && let Some(reason) = endpoint_issue(draft.endpoint.trim())
    {
        checks.push(check("Endpoint", CheckStatus::Fail, reason));
    }
    Ok(checks)
}

impl NodeDbConnectionService {
    /// The session's database and its client, resolved once so that every
    /// step of one operation runs on the same client.
    pub(in crate::services::nodedb) fn here(
        &self,
    ) -> Result<(String, Rc<NativeClient>), StudioError> {
        let database = self
            .session
            .borrow()
            .as_ref()
            .map(|s| s.database.clone())
            .ok_or(StudioError::NotConnected)?;
        let client = self.client(Some(&database))?;
        Ok((database, client))
    }

    /// The change feeds of the session's database, sorted by name.
    pub(in crate::services::nodedb) async fn stream_feeds(
        &self,
    ) -> Result<Vec<ChangeFeed>, StudioError> {
        let (database, client) = self.here()?;
        decode::feeds(&table(&client, "SHOW CHANGE STREAMS").await?, &database)
    }

    /// Studio's checks for a draft. NodeDB 0.6.2 has no server preview, so
    /// the event shape and sample are not reported.
    pub(in crate::services::nodedb) async fn stream_preview(
        &self,
        draft: &FeedDraft,
    ) -> Result<FeedPreview, StudioError> {
        let (database, client) = self.here()?;
        Ok(FeedPreview {
            checks: stream_checks(&client, &database, draft).await?,
            schema: None,
            sample: None,
            checkpoints: Vec::new(),
        })
    }

    /// Create the feed, then read it back and return what the server holds.
    pub(in crate::services::nodedb) async fn stream_create(
        &self,
        draft: &FeedDraft,
    ) -> Result<ChangeFeed, StudioError> {
        let _write = self.outside_tx()?;
        self.limited(async {
            let (database, client) = self.here()?;
            let statement = create_statement(draft)?;
            if let Some(issue) = draft.issues(&[], None).into_iter().next() {
                return Err(StudioError::Rejected {
                    reason: issue.message,
                });
            }
            if let Some(failed) = stream_checks(&client, &database, draft)
                .await?
                .into_iter()
                .find(|c| c.status == CheckStatus::Fail)
            {
                return Err(StudioError::Refused {
                    reason: failed.detail,
                });
            }
            client.query(&statement).await?;
            let name = draft.name.trim();
            let stored = decode::feeds(&table(&client, "SHOW CHANGE STREAMS").await?, &database)?
                .into_iter()
                .find(|f| f.name == name)
                .ok_or_else(|| not_applied(&format!("CREATE CHANGE STREAM {name}")))?;
            if stored.collection != draft.collection() || stored.operations != draft.operations {
                return Err(not_applied(&format!(
                    "CREATE CHANGE STREAM {name} as Studio wrote it (it reports collection `{}` and {})",
                    stored.collection,
                    stored.operations_label()
                )));
            }
            Ok(stored)
        })
        .await
    }

    /// Drop the stream with its consumer groups and their offsets.
    pub(in crate::services::nodedb) async fn stream_drop(
        &self,
        id: &str,
    ) -> Result<(), StudioError> {
        let _write = self.outside_tx()?;
        self.limited(async {
            let (database, client) = self.here()?;
            let name = scoped(id, &database, "change feed")?;
            client.query(&format!("DROP CHANGE STREAM {name}")).await?;
            self.forget_tails(&client, name);
            if names(&client, "SHOW CHANGE STREAMS")
                .await?
                .iter()
                .any(|n| n == name)
            {
                return Err(not_applied(&format!("DROP CHANGE STREAM {name}")));
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> FeedDraft {
        let mut d = FeedDraft::plain("default.orders");
        d.name = "orders_cdc".into();
        d
    }

    #[test]
    fn a_plain_draft_writes_its_operations_in_server_order() {
        let mut d = plain();
        d.toggle(ChangeOp::Update);
        assert_eq!(
            create_statement(&d).ok().as_deref(),
            Some("CREATE CHANGE STREAM orders_cdc ON orders WITH (INCLUDE='INSERT,DELETE')")
        );
    }

    #[test]
    fn a_webhook_endpoint_with_a_quote_is_refused() {
        let mut d = plain();
        d.delivery = DeliveryKind::Webhook;
        // Live: the server posts `x?a=''b''z` for this URL, and drops a
        // trailing `"`. Its WITH parser never undoes `''`.
        for bad in ["https://h.example/x?a='b'z", "https://h.example/x?q=\"y\""] {
            d.endpoint = bad.into();
            let e = create_statement(&d).expect_err(bad);
            assert!(matches!(e, StudioError::Refused { .. }), "{e:?}");
            assert!(e.to_string().contains("%27"), "{e}");
        }
        d.endpoint = "https://h.example/x?a=%27b%27".into();
        assert_eq!(
            create_statement(&d).ok().as_deref(),
            Some(
                "CREATE CHANGE STREAM orders_cdc ON orders WITH (INCLUDE='INSERT,UPDATE,DELETE', URL='https://h.example/x?a=%27b%27')"
            )
        );
    }

    #[test]
    fn a_draft_with_settings_or_an_unsafe_name_is_refused() {
        let mut d = FeedDraft::blank("default.orders");
        d.name = "orders_cdc".into();
        assert!(matches!(
            create_statement(&d),
            Err(StudioError::Refused { .. })
        ));
        for (name, source) in [
            ("Orders", "default.orders"),
            ("x;y", "default.orders"),
            ("ok", "default.a-b"),
        ] {
            let mut d = plain();
            d.name = name.into();
            d.source = source.into();
            assert!(
                matches!(create_statement(&d), Err(StudioError::Refused { .. })),
                "{name} {source}"
            );
        }
        let mut none = plain();
        none.operations.clear();
        assert!(create_statement(&none).is_err());
    }
}
