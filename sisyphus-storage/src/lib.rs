//! Database connections, caller-supplied migrations and generic Local/S3 objects.

pub mod database;
pub mod object_store;
pub mod postgres;
pub mod sqlite;

pub use object_store::S3Config;

#[cfg(test)]
#[path = "../../tests/support/tempdir.rs"]
pub(crate) mod test_tempdir;
