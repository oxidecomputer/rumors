/// ## Keys and their values
mod key;
mod value;
mod update;

use std::collections::BTreeMap;

use rumors::Version;

pub use key::Key;
pub use update::Update;
pub use value::Value;

/// ## A table is a map from keys to values
#[derive(Default)]
pub struct Table {
    entries: BTreeMap<Key, (Version, Option<Value>)>,
    pub applied: Version,
}

/// ## Updating the table
mod apply;

/// ## Reading the table
mod read;
