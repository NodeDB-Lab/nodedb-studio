//! Change stream results as Studio's feed models. No network.
//!
//! Over the native protocol every cell of these results is a string,
//! numbers included, and an absent `new_value` or `old_value` is `""`.

use crate::models::feeds::{ChangeFeed, ChangeOp, FeedConsumer, FeedEvent};
use crate::models::format::date_second;
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::feeds::cursor::Pos;

/// One event a stream read returned, with the position a commit names.
pub(in crate::services::nodedb) struct ReadEvent {
    pub event: FeedEvent,
    pub partition: u32,
    pub pos: Pos,
}

fn malformed(reason: String) -> StudioError {
    StudioError::MalformedRows { reason }
}

fn number<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, StudioError> {
    text.parse()
        .map_err(|_| malformed(format!("{what} `{text}` is not a whole number")))
}

/// The operation a stream event names. Every value 0.7.0 routes to a change
/// stream: INSERT, UPDATE, DELETE from `OpFilter::matches`, and RECOMPUTE
/// from the late-data path (`event/cdc/router.rs`). PUBLISH is a topic's.
pub(in crate::services::nodedb) fn op_of(text: &str) -> Result<ChangeOp, StudioError> {
    match text {
        "INSERT" => Ok(ChangeOp::Insert),
        "UPDATE" => Ok(ChangeOp::Update),
        "DELETE" => Ok(ChangeOp::Delete),
        "RECOMPUTE" => Ok(ChangeOp::Recompute),
        other => Err(malformed(format!(
            "the stream sent an event of kind `{other}`, which Studio does not know"
        ))),
    }
}

/// The operations of a stream's `include` column: `INSERT,UPDATE,DELETE`
/// or a subset, in that order (`OpFilter::display`).
fn operations(text: &str) -> Result<Vec<ChangeOp>, StudioError> {
    text.split(',')
        .filter(|s| !s.is_empty())
        .map(|s| match op_of(s)? {
            op @ (ChangeOp::Insert | ChangeOp::Update | ChangeOp::Delete) => Ok(op),
            ChangeOp::Recompute => Err(malformed(format!(
                "a stream includes `{s}`, which is not a capture choice"
            ))),
        })
        .collect()
}

/// `SHOW CHANGE STREAMS`, sorted by name: the server lists them in no
/// order. Only identity, source and operations are reported.
pub(in crate::services::nodedb) fn feeds(
    table: &Table,
    database: &str,
) -> Result<Vec<ChangeFeed>, StudioError> {
    let mut out = decode_rows(
        table,
        &[
            "name",
            "collection",
            "include",
            "format",
            "owner",
            "created_at",
        ],
        |r| {
            let name = r.field("name")?.to_string();
            Ok(ChangeFeed {
                // The database rides in the id, so an action on a row can
                // tell the database its list came from (`tail::scoped`).
                id: format!("{database}.{name}"),
                name,
                database: database.to_string(),
                collection: r.field("collection")?.to_string(),
                operations: operations(r.field("include")?)?,
                delivery: None,
                settings: None,
            })
        },
    )?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// `SHOW CONSUMER GROUPS ON <feed>`, sorted by name. The server resolves a
/// name a topic shares to the topic, so a row of another stream is refused
/// rather than shown as this feed's consumer.
pub(in crate::services::nodedb) fn consumers(
    table: &Table,
    feed: &str,
) -> Result<Vec<FeedConsumer>, StudioError> {
    let mut out = decode_rows(
        table,
        &["group_name", "stream", "committed_partitions", "owner"],
        |r| {
            let stream = r.field("stream")?;
            if stream != feed {
                return Err(StudioError::Refused {
                    reason: format!(
                        "The server answered for `{stream}`, not the change feed `{feed}`: a topic shares its name. Rename one of them to read the feed's consumers."
                    ),
                });
            }
            let name = r.field("group_name")?.to_string();
            Ok(FeedConsumer {
                id: name.clone(),
                name,
                delivery: None,
            })
        },
    )?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The group names of `SHOW CONSUMER GROUPS ON <stream>`.
pub(in crate::services::nodedb) fn group_names(table: &Table) -> Result<Vec<String>, StudioError> {
    decode_rows(table, &["group_name"], |r| {
        Ok(r.field("group_name")?.to_string())
    })
}

/// `SHOW PARTITIONS ON <feed>`: each partition that holds an event, with
/// the position of its newest one. A partition with no retained event is
/// not listed.
pub(in crate::services::nodedb) fn latest_positions(
    table: &Table,
) -> Result<Vec<(u32, Pos)>, StudioError> {
    decode_rows(
        table,
        &[
            "partition_id",
            "earliest_offset",
            "latest_offset",
            "event_count",
        ],
        |r| {
            Ok((
                number(r.field("partition_id")?, "partition_id")?,
                Pos::parse(r.field("latest_offset")?)?,
            ))
        },
    )
}

/// `2026-06-13 13:40:04.100`, UTC, from epoch milliseconds.
fn received_at(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
    format!("{}.{:03}", date_second(secs, 0), ms % 1000)
}

/// The event as pretty JSON: the server's row with the document values as
/// JSON, and an absent value left out.
fn payload(row: &crate::services::decode::Row<'_>, op: ChangeOp) -> Result<String, StudioError> {
    let mut obj = sonic_rs::Object::new();
    for key in ["collection", "row_id", "lsn", "offset", "partition"] {
        obj.insert(&key, row.field(key)?);
    }
    obj.insert(&"operation", op.label());
    obj.insert(&"event_time_ms", row.field("event_time")?);
    for key in ["new_value", "old_value"] {
        let text = row.field(key)?;
        if text.is_empty() {
            continue;
        }
        let value = sonic_rs::from_str::<sonic_rs::Value>(text)
            .map_err(|e| malformed(format!("{key} is not JSON: {e}")))?;
        obj.insert(&key, value);
    }
    sonic_rs::to_string_pretty(&obj).map_err(|e| malformed(format!("the event: {e}")))
}

/// The rows of `SELECT * FROM STREAM ...`, in the order the server sent
/// them: oldest first.
pub(in crate::services::nodedb) fn events(table: &Table) -> Result<Vec<ReadEvent>, StudioError> {
    decode_rows(
        table,
        &[
            "partition",
            "collection",
            "event_type",
            "row_id",
            "lsn",
            "offset",
            "event_time",
            "new_value",
            "old_value",
        ],
        |r| {
            let partition: u32 = number(r.field("partition")?, "partition")?;
            let token = r.field("offset")?;
            let pos = Pos::parse(token)?;
            let op = op_of(r.field("event_type")?)?;
            let ms: u64 = number(r.field("event_time")?, "event_time")?;
            Ok(ReadEvent {
                event: FeedEvent {
                    // A position is unique within its partition only.
                    id: format!("{partition}@{pos}"),
                    received_at: received_at(ms),
                    op,
                    record_id: r.field("row_id")?.to_string(),
                    delivery: None,
                    payload: payload(&r, op)?,
                },
                partition,
                pos,
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use sonic_rs::JsonValueTrait;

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

    const EVENT_COLS: [&str; 10] = [
        "sequence",
        "partition",
        "collection",
        "event_type",
        "row_id",
        "lsn",
        "offset",
        "event_time",
        "new_value",
        "old_value",
    ];

    /// Every event kind 0.7.0 can route to a stream is classified, and
    /// anything else is an error, never a normal-looking operation.
    #[test]
    fn every_server_event_kind_is_classified() {
        for (text, op) in [
            ("INSERT", ChangeOp::Insert),
            ("UPDATE", ChangeOp::Update),
            ("DELETE", ChangeOp::Delete),
            ("RECOMPUTE", ChangeOp::Recompute),
        ] {
            assert_eq!(op_of(text).ok(), Some(op), "{text}");
        }
        for other in ["PUBLISH", "BULK_INSERT(3)", "HEARTBEAT", "insert", ""] {
            assert!(op_of(other).is_err(), "{other}");
        }
    }

    #[test]
    fn a_stream_row_decodes_with_its_position() {
        let t = table(
            &EVENT_COLS,
            &[&[
                "2",
                "416",
                "src",
                "UPDATE",
                "a1",
                "12143",
                "0:212:2",
                "1795276958988",
                r#"{"id":"a1","n":11}"#,
                r#"{"id":"a1","n":1}"#,
            ]],
        );
        let out = events(&t).expect("decodes");
        let e = &out[0];
        assert_eq!((e.partition, e.pos.to_string()), (416, "0:212:2".into()));
        assert_eq!(e.event.id, "416@0:212:2");
        assert_eq!(e.event.op, ChangeOp::Update);
        assert_eq!(e.event.record_id, "a1");
        assert_eq!(e.event.delivery, None);
        assert_eq!(e.event.received_at, "2026-11-21 16:02:38.988");
        let v: sonic_rs::Value = sonic_rs::from_str(&e.event.payload).expect("json");
        assert_eq!(v["new_value"]["n"].as_i64(), Some(11));
        assert_eq!(v["old_value"]["n"].as_i64(), Some(1));
        assert_eq!(v["offset"].as_str(), Some("0:212:2"));
    }

    #[test]
    fn an_absent_value_is_left_out_not_shown_empty() {
        let t = table(
            &EVENT_COLS,
            &[&[
                "2",
                "416",
                "src",
                "INSERT",
                "a1",
                "1",
                "0:1:2",
                "0",
                r#"{"id":"a1"}"#,
                "",
            ]],
        );
        let payload = &events(&t).expect("decodes")[0].event.payload;
        assert!(!payload.contains("old_value"), "{payload}");
    }

    #[test]
    fn a_bad_number_or_token_is_an_error_not_zero() {
        let row = |partition: &'static str, offset: &'static str, time: &'static str| {
            table(
                &EVENT_COLS,
                &[&[
                    "2", partition, "s", "INSERT", "a", "1", offset, time, "{}", "",
                ]],
            )
        };
        assert!(events(&row("x", "0:1:2", "0")).is_err());
        assert!(events(&row("1", "0:1", "0")).is_err());
        assert!(events(&row("1", "0:1:2", "soon")).is_err());
        assert!(events(&row("1", "0:1:2", "0")).is_ok());
    }

    #[test]
    fn the_setting_fallback_is_an_error_not_an_empty_list() {
        let t = table(&["setting"], &[&[""]]);
        assert!(events(&t).is_err());
        assert!(feeds(&t, "default").is_err());
        assert!(consumers(&t, "f").is_err());
    }

    #[test]
    fn feeds_sort_by_name_and_report_only_what_the_server_does() {
        let cols = [
            "name",
            "collection",
            "include",
            "format",
            "owner",
            "created_at",
        ];
        let t = table(
            &cols,
            &[
                &["b_feed", "*", "INSERT", "json", "nodedb", "1795276957"],
                &[
                    "a_feed",
                    "src",
                    "INSERT,UPDATE,DELETE",
                    "json",
                    "nodedb",
                    "1",
                ],
            ],
        );
        let out = feeds(&t, "default").expect("decodes");
        assert_eq!(out[0].name, "a_feed");
        assert_eq!(out[0].id, "default.a_feed", "the id names its database");
        assert_eq!(out[0].operations, ChangeOp::ALL);
        assert_eq!(out[1].collection, "*");
        assert_eq!(out[1].operations, [ChangeOp::Insert]);
        assert!(
            out.iter()
                .all(|f| f.delivery.is_none() && f.settings.is_none())
        );
        let bad = table(&cols, &[&["x", "src", "INSERT,TRUNCATE", "json", "n", "1"]]);
        assert!(feeds(&bad, "default").is_err());
    }

    #[test]
    fn partitions_give_their_newest_position() {
        let cols = [
            "partition_id",
            "earliest_offset",
            "latest_offset",
            "event_count",
        ];
        let t = table(&cols, &[&["0", "0:874:1", "0:875:2", "2"]]);
        let out = latest_positions(&t).expect("decodes");
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].0, out[0].1.to_string()), (0, "0:875:2".into()));
        assert!(latest_positions(&table(&cols, &[&["0", "0:1:2", "0:875", "1"]])).is_err());
        assert!(latest_positions(&table(&["setting"], &[&[""]])).is_err());
    }

    #[test]
    fn consumers_of_another_stream_are_refused() {
        let cols = ["group_name", "stream", "committed_partitions", "owner"];
        let ok = table(&cols, &[&["g2", "f", "0", "n"], &["g1", "f", "1", "n"]]);
        let names: Vec<_> = consumers(&ok, "f")
            .expect("decodes")
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["g1", "g2"]);
        let topic = table(&cols, &[&["g1", "topic:f", "1", "n"]]);
        assert!(matches!(
            consumers(&topic, "f"),
            Err(StudioError::Refused { .. })
        ));
    }
}
