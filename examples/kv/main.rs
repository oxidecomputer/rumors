#![allow(clippy::empty_line_after_doc_comments)]

/*!
An eventually consistent key-value store, replicated by causal gossip.

This example is the literate source code for the [`rumors::tutorial`].

To read the latest version online in a single page, go to
https://docs.rs/rumors/latest/rumors/tutorial/index.html.

Alternatively, you can read the tutorial here, in the source code. Treat
this `main.rs` as your table of contents, and read each module in order.
*/

pub use run::main;

mod introduction;

/// # Setting up the project
mod setup;

/// # The model: a key-value store
mod table;

/// # A replicated table
mod replica;

/// # A node is a replica which can talk to peers
mod node;

/// # mTLS: authentication and authorization between replicas
mod tls;

/// # The lifecycle of a node in terms of its transport
mod lifecycle;

/// # A RESTful HTTP API for each node
mod api;

/// # A command-line interface for the node
mod cli;

/// # Configuring `tracing`
mod tracing_config;

/// # And finally... `main()`
mod run;
