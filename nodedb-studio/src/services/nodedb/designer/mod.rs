//! The Designer on a NodeDB server: the catalog it draws, Studio's own
//! staged changes, and the review and apply of them.

mod apply;
mod base;
mod catalog;
mod check;
#[cfg(test)]
mod live;
pub(super) use base::DesignKey;
