/// ## Read operations
///
/// ### Getting the whole table
mod list;

/// ### Reading a specific key
mod read;

/// ## Write operations
mod update;

/// ### Setting the value for a key (or the values for several keys)
mod insert;

/// ### Deleting keys
mod remove;

use std::sync::Arc;

use axum::Router;
use axum::routing::get;

use crate::node::Node;

use insert::insert;
use list::list;
use read::read;
use remove::remove;

/// ## Putting the whole API together
pub fn router(node: Arc<Node>) -> Router {
    Router::new()
        .route("/", get(list).post(insert))
        .route("/{key}", get(read).delete(remove))
        .with_state(node)
}
