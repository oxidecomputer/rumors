pub use crate as prev;
/**

In this tutorial, we will start from scratch and build up a complete running
application: a replicated key-value store using `rumors` to synchronize
state between its nodes.

**We will do this in exactly <!-- line count --> lines of code.** Despite this
brevity, our application will feature:

- authentication and authorization via mutual TLS
- a RESTful HTTP API
- graceful shutdown
- error handling
- tracing
- ...and more!

The intent of this tutorial is to present this application *as you might
actually write it*: succinct, but idiomatic, making use of the third-party
libraries you would actually want to use.

# A sneak preview

This tutorial is included in the `rumors` crate as
[`examples/kv`](https://github.com/oxidecomputer/rumors/tree/main/examples/kv),
so you can run it immediately.

```bash
$ git clone https://github.com/oxidecomputer/rumors && cd rumors
```

Let's take a peek at what we'll be building...

## Running KV nodes

First, we'll start two different KV store nodes.

Each node needs to bind two ports: its *HTTP* port, for the API we'll
interact with, and its *gossip* port, for the `rumors` protocol between
nodes. We'll use ports in the 800x range for HTTP, and ports in the 900x
range for gossip, so that our two nodes will be *reachable by us* at
`localhost:8000` and `:8001`, but will *reach each other* at
`localhost:9000` and `:9001`, respectively.

Let's set them up!

```bash
$ cargo run --release --example kv -- --http 8000 --gossip 9000
INFO kv::tls: created path=kv-credentials/credentials.pem
INFO kv: listening gossip=0.0.0.0:9000 http=127.0.0.1:8000
```

The second one should be told to peer with the first, so that they can talk.

```bash
$ cargo run --release --example kv -- --http 8001 --gossip 9001 --peer 9000
INFO kv: listening gossip=0.0.0.0:9001 http=127.0.0.1:8001
```

Notice that when not otherwise specified, HTTP binds to `127.0.0.1`, so it's
only reachable locally, but gossip binds to `0.0.0.0`. You may also notice
that the first node created a file `credentials.pem` when we started it. If
you copy `credentials.pem` to a second machine (or a third...), it will
authenticate that machine so that it can join the same gossip network. We'll
see how this works later on --- for now, let's keep playing on one machine.

## Using the replicated KV store

Then in a third terminal, we'll interact with the replicated store, and see
how it works.

We write `"greeting" = "hello"` to the first node...

```bash
$ curl -d greeting=hello localhost:8000
```

...and then we can read the value of "greeting" from the second node:

```bash
$ curl localhost:8001/greeting
hello
```

And if we delete "greeting" from the second node...

```bash
$ curl -X DELETE localhost:8001/greeting
```

...then it's gone on the first node as well:

```bash
$ curl -i localhost:8000/greeting
HTTP/1.1 404 Not Found
```

<!-- The rendered tutorial explains here how you can follow along by pasting its
code snippets progressively into a single `main.rs` file. -->

*/
pub use crate::setup as next;
