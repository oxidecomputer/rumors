pub use crate::lifecycle as prev;

/**

As we've been building this application, we've taken care to propagate the
capability to read and write the underlying replicated state through each level
of abstraction. However, it is not yet exposed in a way that could be used by
any actor outside the gossip network.

We'd like our replicated key-value store to present as a simple HTTP API to
whoever uses it; they shouldn't have to care that it's using [`rumors`] under
the hood, they should just see it as a normal web service.

We'll use the [`axum`] crate to build out this API, calling into an implicitly
provided `State<Arc<Node>>` to query and affect our local replica.

*/

/// ## Read operations

/// ### Getting the whole table

/**

The `/` endpoint is going to list the entire contents of the store as a JSON
map. Because [`BTreeMap`] is already serializable, we just need to wrap it in
[`axum`]'s [`Json`] constructor to effect this.

*/
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;

use crate::node::Node;
use crate::table::{Key, Value};

pub async fn list(State(node): State<Arc<Node>>) -> Json<BTreeMap<Key, Value>> {
    Json(node.entries())
}

/// ### Reading a specific key

/**

For any other endpoint `/<KEY>`, `GET` will read the specific value, if any, at
the key, or return [`NOT_FOUND`](StatusCode::NOT_FOUND).

*/
use axum::extract;
use axum::http::StatusCode;

pub async fn read(
    State(node): State<Arc<Node>>,
    extract::Path(key): extract::Path<Key>,
) -> Result<String, StatusCode> {
    node.get(&key)
        .map(Value::into_inner)
        .ok_or(StatusCode::NOT_FOUND)
}

/// ## Write operations

/**

For applying updates, we'll first write a helper function that translates the
output of `Node::update` into [`StatusCode`] responses:

*/
use crate::table::Update;

pub async fn update(node: &Node, updates: &[Update]) -> Result<StatusCode, (StatusCode, String)> {
    match node.update(updates).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))),
    }
}

/// ### Setting the value for a key (or the values for several keys)

/**

Then, we'll accept `POST` requests with form content to set any number of
key-value pairs, atomically. Because `Node::update` won't return until the
updates are locally observed as applied to our own state, the caller of this API
will be certain that if they read those keys immediately afterwards, they'll
read their own writes (at least on this replica!).

*/
use axum::Form;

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

/**

We don't provide a multi-delete affordance, for concision, so deleting keys is a
`DELETE` for a single path, one at a time.

*/

pub async fn remove(
    State(node): State<Arc<Node>>,
    extract::Path(key): extract::Path<Key>,
) -> Result<StatusCode, (StatusCode, String)> {
    update(&node, &[Update::remove(key)]).await
}

/// ## Putting the whole API together

/**

And then we can put all this together into a router that bundles together all
our [CRUD](https://en.wikipedia.org/wiki/Create,_read,_update_and_delete)
operations:

*/
use axum::Router;
use axum::routing::get;

pub fn router(node: Arc<Node>) -> Router {
    Router::new()
        .route("/", get(list).post(insert))
        .route("/{key}", get(read).delete(remove))
        .with_state(node)
}

/**

Tada, an API!

*/
pub use crate::cli as next;
