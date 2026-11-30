//! An eventually consistent key-value store, replicated by causal gossip.

/// # The model: a key-value store
mod table;

/// # A replicated table
mod replica;

/// # A node is a replica which can talk to peers
mod node;

/// # mTLS: authentication and authorization between replicas
///
/// ## Credentials for membership in the gossip network
mod credentials;
/// ## Configuring mTLS using our credentials
mod tls;

/// # The lifecycle of a node in terms of its transport
mod transport;

/// # A RESTful HTTP API for each and every node
mod api;

/// # A command-line interface for the node
mod cli;

/// # Configuring `tracing`
mod log_to_stderr;

use std::net::SocketAddr;

use anyhow::{Context, Result};
use tokio::net::TcpListener;

/// # And finally... `main()`
///
/// Okay, we're *almost* at `main()`, just one more helper function:
async fn listen(addr: SocketAddr) -> Result<(SocketAddr, TcpListener)> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("listening on {addr}"))?;
    Ok((listener.local_addr()?, listener))
}

use std::error::Error;

use clap::Parser;
use tracing::{error, info};

use crate::api::router;
use crate::cli::Cli;
use crate::credentials::Credentials;
use crate::log_to_stderr::log_to_stderr;
use crate::node::Node;
use crate::tls::Tls;

/// And, if you've made it this far, here we have it: a *proper* `main()`
/// function, which --- if you've been following along this whole time --- you
/// can paste over that stub `main() {}` at the bottom of your `main.rs`.
///
/// This function shouldn't be particularly surprising. It just puts together all
/// the top-level bits we've built so far:
///
/// - Install our `tracing` subscriber so that our logs print to the console;
/// - Parse the provided command-line options into our `Cli` struct;
/// - Start listening on both the gossip and HTTP addresses specified on the CLI;
/// - Load (or create) our self-signed mTLS credentials from/to disk;
/// - Start the node, configured with those credentials;
/// - Serve the HTTP API, waiting for Ctrl-C to gracefully shut down the API
///   server;
/// - Finally, gracefully shut down the gossip node.
#[tokio::main]
async fn main() -> Result<()> {
    log_to_stderr();

    let options = Cli::parse();

    let (gossip_addr, gossip) = listen(options.gossip).await?;
    let (http_addr, http) = listen(options.http).await?;

    let tls = Tls::new(Credentials::load_or_create(&options.credentials)?)?;
    let node = Node::new(options.bookmarks_dir);
    node.start(&tls, gossip, &options.peers).await?;

    info!(gossip = %gossip_addr, http = %http_addr, "listening");
    axum::serve(http, router(node.clone()))
        .with_graceful_shutdown(async {
            if let Err(e) = tokio::signal::ctrl_c().await {
                error!(error = &e as &dyn Error);
            }
        })
        .await?;

    node.shutdown(&tls, &options.peers).await;
    Ok(())
}
