//! Search: keyword search, the full-text index list, and the writes that
//! create and rebuild a full-text index.

pub mod base;
pub mod catalog;
#[cfg(test)]
mod live;
pub mod run;
pub mod write;
