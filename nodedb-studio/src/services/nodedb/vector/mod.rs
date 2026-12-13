//! Vector: the vector fields of a database, an index's status, and the
//! nearest-neighbour search over a field.

pub mod base;
pub mod catalog;
#[cfg(test)]
mod live;
pub mod search;
