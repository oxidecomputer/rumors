pub use crate::lifecycle as prev;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;

use crate::node::Node;
use crate::table::{Key, Value};

/// ## Read operations

/// ### Getting the whole table

pub async fn list(State(node): State<Arc<Node>>) -> Json<BTreeMap<Key, Value>> {
    Json(node.entries())
}

use axum::extract;
use axum::http::StatusCode;

/// ### Reading a specific key

pub async fn read(
    State(node): State<Arc<Node>>,
    extract::Path(key): extract::Path<Key>,
) -> Result<String, StatusCode> {
    node.get(&key)
        .map(Value::into_inner)
        .ok_or(StatusCode::NOT_FOUND)
}

use crate::table::Update;

/// ## Write operations

pub async fn update(node: &Node, updates: &[Update]) -> Result<StatusCode, (StatusCode, String)> {
    match node.update(updates).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))),
    }
}

use axum::Form;

/// ### Setting the value for a key (or the values for several keys)

pub async fn insert(
    State(node): State<Arc<Node>>,
    Form(pairs): Form<BTreeMap<Key, Value>>,
) -> Result<StatusCode, (StatusCode, String)> {
    let updates: Vec<Update> = pairs
        .into_iter()
        .map(|(key, value)| Update::insert(key, value))
        .collect();
    update(&node, &updates).await
}

/// ### Deleting keys

pub async fn remove(
    State(node): State<Arc<Node>>,
    extract::Path(key): extract::Path<Key>,
) -> Result<StatusCode, (StatusCode, String)> {
    update(&node, &[Update::remove(key)]).await
}

use axum::Router;
use axum::routing::get;

/// ## Putting the whole API together

pub fn router(node: Arc<Node>) -> Router {
    Router::new()
        .route("/", get(list).post(insert))
        .route("/{key}", get(read).delete(remove))
        .with_state(node)
}

pub use crate::cli as next;
