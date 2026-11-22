//! Topics over NodeDB 0.6.2 `CREATE TOPIC`, `PUBLISH` and consumer groups.
//!
//! Wired: the topic list, a topic's consumer groups, create and publish. A
//! topic has one partition, no message key, and no committed offset a
//! statement can read, so range reads and offset resets are
//! `Unsupported`, and `StreamsCaps::topic_offsets` hides them.

mod base;
pub mod decode;
#[cfg(test)]
mod live;
