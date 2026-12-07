//! Read-only Unity format code adapted from unity-rs-core 0.6.3 (MIT).
//! The upstream copyright and license are in `format/LICENSE-MIT`.

pub(super) mod bundle;
mod endian;
mod error;
pub(super) mod file_type;
pub(super) mod layout_cache;
pub(super) mod monobehaviour;
pub(super) mod serialized;
mod serialized_file;
pub(super) mod source;
pub(super) mod type_tree;
pub(super) mod unity_version;

pub(super) use error::{Error, Result};
