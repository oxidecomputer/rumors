pub use crate::api as prev;

use std::fmt::Display;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Result, ensure};
use clap::Parser;
use http::uri::Authority;

use crate::tls::DEFAULT_GOSSIP_PORT;

/**

We're getting real close to being able to run our application. But, we need a
*way* to run it: a command line interface.

First, we'll need some parsing helper functions, which fill in defaults when an
address is underspecified. For example, these let you use a bare port number
where applicable, or a host with a port inferred to be the default, etc.

*/

fn with_host(address: &str, host: impl Display) -> String {
    match address.strip_prefix(':') {
        Some(port) => format!("{host}:{port}"),
        None if address.bytes().all(|b| b.is_ascii_digit()) => format!("{host}:{address}"),
        None => address.to_owned(),
    }
}

fn parse_gossip(address: &str) -> Result<SocketAddr> {
    Ok(with_host(address, Ipv4Addr::UNSPECIFIED).parse()?)
}

fn parse_http(address: &str) -> Result<SocketAddr> {
    Ok(with_host(address, Ipv4Addr::LOCALHOST).parse()?)
}

fn parse_peer(address: &str) -> Result<Authority> {
    let address = with_host(address, "localhost");
    let authority: Authority = address.parse()?;
    let host = authority.host();
    let understood = match authority.port_u16() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    ensure!(
        understood == address,
        "expected HOST, HOST:PORT, PORT, or :PORT"
    );
    Ok(authority)
}

/**

With those helper functions, we can use [`clap`] to derive a CLI from a simple
struct enumerating the available flags.

*/

const DEFAULT_HTTP_PORT: u16 = 8000;

#[derive(Debug, Parser)]
pub struct Cli {
    #[arg(long, default_value = "kv-credentials")]
    pub credentials: PathBuf,
    #[arg(long = "bookmarks", default_value = "kv-bookmarks")]
    pub bookmarks_dir: PathBuf,
    #[arg(
        long,
        value_parser = parse_gossip,
        default_value_t = SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_GOSSIP_PORT)),
    )]
    pub gossip: SocketAddr,
    #[arg(
        long,
        value_parser = parse_http,
        default_value_t = SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_HTTP_PORT)),
    )]
    pub http: SocketAddr,
    #[arg(long = "peer", value_parser = parse_peer)]
    pub peers: Vec<Authority>,
}

pub use crate::tracing_config as next;
