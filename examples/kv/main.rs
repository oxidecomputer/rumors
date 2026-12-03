#![allow(
    clippy::empty_line_after_doc_comments,
    clippy::empty_line_after_outer_attr,
    clippy::items_after_test_module,
    missing_docs
)]

/*!

This example implements an eventually consistent replicated key-value store,
using [`rumors`] for causal gossip between nodes, with an HTTP API for
manipulating the store.

The source files herein are identical in meaningful content to the source as
presented in the [`rumors::tutorial`] module of the crate. The tutorial presents
a "flattened" view, where each code snippet can be progressively pasted into
`main.rs` to form a single, long file. The flattened view in the tutorial is
generated from this example's source code at build time.

To read the latest version online in a single page, go to
<https://docs.rs/rumors/latest/rumors/tutorial/index.html>.

Alternatively, you can read the tutorial here, in the source code. Treat this
`main.rs` as your table of contents, and read each module in order. Each module
starts with `pub use crate::___ as prev;` and ends with `pub use crate::___ as
next;`, so you can use your IDE's "go to definition" to page through the
tutorial in order without returning to this index.

*/

/// # Introduction
pub mod introduction;

/// # Setting up the project
pub mod setup;

/// # The model: a key-value store
pub mod table;

/// # A replicated table
pub mod replica;

/// # A node is a replica which can talk to peers
pub mod node;

/// # mTLS: authentication and authorization between replicas
pub mod tls;

/// # The lifecycle of a node in terms of its transport
pub mod lifecycle;

/// # A RESTful HTTP API for the node
pub mod api;

/// # A command-line interface for the node
pub mod cli;

/// # Configuring `tracing`
pub mod tracing_config;

/// # And finally... `main()`
pub mod run;
pub use run::main;

/// # What have we built?
pub mod conclusion;
