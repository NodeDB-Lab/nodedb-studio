//! How far a tail read, and what it may commit.
//!
//! NodeDB keeps one cursor per partition for a consumer group. A read
//! (`SELECT * FROM STREAM s CONSUMER GROUP g`) never moves it, and a commit
//! moves it to the position it names. On 0.7.0 a bare `COMMIT OFFSETS` commits
//! the buffer's tail, so it skips events nobody read: Studio never sends it.
//!
//! The rule: per partition, Studio commits the highest position a read
//! returned to the caller, and nothing else. The server's buffer keeps each
//! partition in position order and a read takes the first `LIMIT` events
//! after the cursor, so the events a read returns for one partition are
//! every event of that partition up to the highest one. Committing that
//! position skips nothing the caller did not get.

use std::collections::BTreeMap;
use std::fmt;

use crate::services::error::StudioError;

/// A position in one partition: `epoch:index:sequence`, ordered in that
/// order (`nodedb/src/event/cdc/offset.rs`). The server's `offset` column
/// and `COMMIT OFFSET ... AT` use this text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::services::nodedb) struct Pos {
    epoch: u64,
    index: u64,
    sequence: u64,
}

impl Pos {
    /// Parse the three-part token an event row carries. The two-part form
    /// acknowledges a whole write and never names one event, so a read row
    /// with it is malformed.
    pub fn parse(token: &str) -> Result<Self, StudioError> {
        let bad = || StudioError::MalformedRows {
            reason: format!(
                "the event offset `{token}` is not epoch:index:sequence, so Studio cannot commit it"
            ),
        };
        let mut parts = token
            .split(':')
            .map(|p| p.parse::<u64>().map_err(|_| bad()));
        let pos = Pos {
            epoch: parts.next().ok_or_else(bad)??,
            index: parts.next().ok_or_else(bad)??,
            sequence: parts.next().ok_or_else(bad)??,
        };
        match parts.next() {
            Some(_) => Err(bad()),
            None => Ok(pos),
        }
    }
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.epoch, self.index, self.sequence)
    }
}

/// One tail's read and commit positions, by partition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::services::nodedb) struct Cursor {
    /// The highest position each partition returned to the caller.
    read: BTreeMap<u32, Pos>,
    /// The position the server last confirmed committed, by partition.
    committed: BTreeMap<u32, Pos>,
}

impl Cursor {
    /// Record events a read returned to the caller.
    pub fn returned(&mut self, events: impl IntoIterator<Item = (u32, Pos)>) {
        for (partition, pos) in events {
            let high = self.read.entry(partition).or_insert(pos);
            if pos > *high {
                *high = pos;
            }
        }
    }

    /// What a commit sends: per partition, the highest returned position
    /// the server has not confirmed. Empty when nothing new was returned.
    pub fn due(&self) -> Vec<(u32, Pos)> {
        self.read
            .iter()
            .filter(|(p, pos)| self.committed.get(p).is_none_or(|c| *pos > c))
            .map(|(p, pos)| (*p, *pos))
            .collect()
    }

    /// Record that the server committed `pos` on `partition`.
    pub fn committed(&mut self, partition: u32, pos: Pos) {
        let high = self.committed.entry(partition).or_insert(pos);
        if pos > *high {
            *high = pos;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(token: &str) -> Pos {
        Pos::parse(token).expect("a token")
    }

    #[test]
    fn a_token_round_trips_and_orders_by_epoch_index_sequence() {
        assert_eq!(pos("0:212:2").to_string(), "0:212:2");
        assert!(pos("0:944:2") < pos("0:944:4"));
        assert!(pos("0:944:6") < pos("0:945:2"));
        assert!(pos("0:99999:2") < pos("1:1:2"));
    }

    #[test]
    fn a_malformed_token_is_a_typed_error() {
        for bad in [
            "",
            "0:212",
            "0:212:2:9",
            "a:1:2",
            "0:-1:2",
            "0::2",
            " 0:1:2",
        ] {
            assert!(
                matches!(Pos::parse(bad), Err(StudioError::MalformedRows { .. })),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn nothing_returned_means_nothing_to_commit() {
        assert!(Cursor::default().due().is_empty());
    }

    #[test]
    fn a_commit_names_the_highest_returned_position_per_partition() {
        let mut c = Cursor::default();
        c.returned([
            (416, pos("0:212:2")),
            (213, pos("0:220:2")),
            (416, pos("0:215:4")),
        ]);
        assert_eq!(c.due(), [(213, pos("0:220:2")), (416, pos("0:215:4"))]);
    }

    /// The regression the tail guards against: a commit never reaches an
    /// event the caller did not get, however far the server's tail moved.
    #[test]
    fn a_commit_never_passes_what_was_returned() {
        let mut c = Cursor::default();
        c.returned([(1, pos("0:10:2")), (1, pos("0:11:2"))]);
        // The server holds 0:12:2 and later, unread: nothing names them.
        assert_eq!(c.due(), [(1, pos("0:11:2"))]);
        c.committed(1, pos("0:11:2"));
        assert!(c.due().is_empty(), "a confirmed commit is not sent again");
        // A re-read before a commit returns the same events: nothing new.
        c.returned([(1, pos("0:10:2")), (1, pos("0:11:2"))]);
        assert!(c.due().is_empty());
        c.returned([(1, pos("0:12:2"))]);
        assert_eq!(c.due(), [(1, pos("0:12:2"))]);
    }

    #[test]
    fn an_unconfirmed_commit_is_due_again() {
        let mut c = Cursor::default();
        c.returned([(1, pos("0:10:2"))]);
        let first = c.due();
        // The commit's answer never arrived: the same position is due.
        assert_eq!(c.due(), first);
        c.committed(1, pos("0:10:2"));
        // An older confirmation arriving late does not move it back.
        c.committed(1, pos("0:9:2"));
        assert!(c.due().is_empty());
    }
}
