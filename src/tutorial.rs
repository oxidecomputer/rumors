//! A practical guide: using `rumors` to build an eventually-consistent
//! replicated KV store.
//!
//! In this tutorial, we will start from scratch and build up a complete running
//! application: a replicated key-value store using `rumors` to synchronize
//! state between its nodes.
//!
//! **We will do this in exactly
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/kv/lines.txt"))]
//! lines of code.** Despite this brevity, our application will feature:
//!
//! - authentication and authorization via mutual TLS
//! - a RESTful HTTP API
//! - graceful shutdown
//! - error handling
//! - tracing
//! - ...and more!
//!
//! The intent of this tutorial is to present this application *as you might
//! actually write it*: succinct, but idiomatic, making use of the third-party
//! libraries you would actually want to use.
//!
//! # A sneak preview
//!
//! This tutorial is included in the `rumors` crate as
//! [`examples/kv`](https://github.com/oxidecomputer/rumors/tree/main/examples/kv),
//! so you can run it immediately.
//!
//! ```bash
//! $ git clone https://github.com/oxidecomputer/rumors && cd rumors
//! ```
//!
//! Let's take a peek at what we'll be building...
//!
//! ## Running KV nodes
//!
//! First, we'll start two different KV store nodes.
//!
//! Each node needs to bind two ports: its *HTTP* port, for the API we'll
//! interact with, and its *gossip* port, for the `rumors` protocol between
//! nodes. We'll use ports in the 800x range for HTTP, and ports in the 900x
//! range for gossip, so that our two nodes will be *reachable by us* at
//! `localhost:8000` and `:8001`, but will *reach each other* at
//! `localhost:9000` and `:9001`, respectively.
//!
//! Let's set them up!
//!
//! ```bash
//! $ cargo run --release --example kv -- --http 8000 --gossip 9000
//! INFO kv::credentials::store: created path=kv-credentials/credentials.pem
//! INFO kv: listening gossip=0.0.0.0:9000 http=127.0.0.1:8000
//! ```
//!
//! The second one should be told to peer with the first, so that they can talk.
//!
//! ```bash
//! $ cargo run --release --example kv -- --http 8001 --gossip 9001 --peer 9000
//! INFO kv: listening gossip=0.0.0.0:9001 http=127.0.0.1:8001
//! ```
//!
//! Notice that when not otherwise specified, HTTP binds to `127.0.0.1`, so it's
//! only reachable locally, but gossip binds to `0.0.0.0`. You may also notice
//! that the first node created a file `credentials.pem` when we started it. If
//! you copy `credentials.pem` to a second machine (or a third...), it will
//! authenticate that machine so that it can join the same gossip network. We'll
//! see how this works later on --- for now, let's keep playing on one machine.
//!
//! ## Using the replicated KV store
//!
//! Then in a third terminal, we'll interact with the replicated store, and see
//! how it works.
//!
//! ```bash
//! # We write "greeting" = "hello" to the first node...
//! $ curl -d greeting=hello localhost:8000
//!
//! # ...and then we can read the value of "greeting" from the second node:
//! $ curl localhost:8001/greeting
//! hello
//!
//! # And if we delete "greeting" from the second node...
//! $ curl -X DELETE localhost:8001/greeting
//!
//! # ...then it's gone on the first node as well:
//! $ curl -i localhost:8000/greeting
//! HTTP/1.1 404 Not Found
//! ```
//!
//! # How to read this tutorial
//!
//! The rest of this document is a kind of "literate Rust program": each code
//! block progressively builds on the prior, so that any prefix of the tutorial
//! will compile on its own, depending only on things we've already discussed.
//! We'll `use` new dependencies right when we need them, in-line with the rest
//! of the code.
//!
//! The only exception is `fn main() {}`, which we'll unveil at the bottom of
//! the tutorial, but which, in order to compile your code, you need defined
//! from the get-go. So, if you want to follow along, you'll start with a
//! `main.rs` which looks like this:
//!
//! ```rust
//! // Follow the tutorial here...
//!
//! fn main() {} // <-- Replace this at the very end!
//! ```
//!
//! When we finish building the application, your final step will be to replace
//! that `main()` stub with the *actual* main function which runs the key-value
//! store, using everything we've built above it.
//!
//! You can also consult [this crate's `kv`
//! example](https://github.com/oxidecomputer/rumors/tree/main/examples/kv),
//! which shows the same project split into hierarchical Rust modules, rather
//! than this tutorial's presentation as one flat file. The two are otherwise
//! entirely identical: `cargo run --example kv` runs precisely the code you'll
//! read (and write!) below.
//!
//! # Setting up the project
//!
//! Start a fresh binary crate (`cargo new kv`) and set up your crate's
//! dependencies in your `Cargo.toml`:
//!
#![doc = tutorial!("Cargo.toml")]
#![doc = tutorial!("body")]
//!
//! # What have we built?
