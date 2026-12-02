pub use crate::tracing_config as prev;

/**

Okay, we're *almost* at `main()`, just one more helper function to bind a
listener on a socket and return the address and the listener:

*/
use std::net::SocketAddr;

use anyhow::{Context, Result};
use tokio::net::TcpListener;

async fn listen(addr: SocketAddr) -> Result<(SocketAddr, TcpListener)> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("listening on {addr}"))?;
    Ok((listener.local_addr()?, listener))
}

/**

And, if you've made it this far, here we have it: a *proper* `main()`
function, which --- if you've been following along this whole time --- you
can paste over that stub `main() {}` at the bottom of your `main.rs`.

*/
use std::error::Error;

use clap::Parser;
use tracing::{error, info};

use crate::api::router;
use crate::cli::Cli;
use crate::node::Node;
use crate::tls::{Credentials, Tls};
use crate::tracing_config::trace_to_stderr;

#[tokio::main]
pub async fn main() -> Result<()> {
    trace_to_stderr();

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

/**

This function shouldn't be particularly surprising. It just puts together all
the top-level bits we've built so far:

- Install our [`tracing`] subscriber so that our logs print to the console;
- Parse the provided command-line options into our `Cli` struct;
- Start listening on both the gossip and HTTP addresses specified on the CLI;
- Load (or create) our self-signed mTLS credentials from/to disk;
- Start the node, configured with those credentials;
- Serve the HTTP API, waiting for Ctrl-C to gracefully shut down the API server;
- Finally, gracefully shut down the gossip node.

*/
pub use crate::conclusion as next;
