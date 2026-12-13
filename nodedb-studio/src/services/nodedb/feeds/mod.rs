//! Change feeds over NodeDB 0.7.0 change streams and consumer groups.
//!
//! Wired: the feed list, a feed's consumer groups, create and delete,
//! Studio's own checks for a draft, and Studio's tail. A stream reports
//! only its name, source and operations, so the rest of a feed is "not
//! reported". Pause, edit, delivery attempts and a read of the retained
//! events without a consumer group have no source: each is
//! `Unsupported`, and `StreamsCaps` hides it.

mod base;
pub mod cursor;
pub mod decode;
#[cfg(test)]
mod live;
mod runs;
pub mod tail;
pub mod write;
