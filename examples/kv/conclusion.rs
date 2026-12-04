pub use crate::run as prev;
/**

In only <!-- line count --> lines of idiomatic Rust, we've created an
eventually-consistent replicated key-value store with an HTTP API. While there
remained some application-level nuances we needed to work out for ourselves,
[`rumors`] solved the hardest part for us: delivering our application's messages
efficiently so that we could synchronize our state.

As in the sneak peek at the top of the tutorial, we can now run any number of
`kv` nodes, connecting them to each other by gossip, and interacting with the
replicated store via any of their HTTP endpoints. If you have access to multiple
machines, I encourage you to try it out across the network, by copying one
instance's `credentials.pem` to the other machine(s) to authenticate them. In
this setting, you'll observe that even with a great many messages stored in
[`rumors`], and even with higher network latency, messages propagate *very
fast*. That's [`rumors`] doing its job.

## Closing thoughts

Before you take this example into production, I leave you with some exercises
for the reader:

- How should authentication work with more fine-grained and revocable
  authorization tokens than our self-signed credentials?

- What about adding rate-limiting for the HTTP API? Pagination?

- Could values be given a TTL, and how would that be enforced consistently,
  given that there might be disagreement about wall-clock time between nodes?

- Can we change the underlying model from a simple key-value store to some other
  data structure?

If you are experimenting with this example and find that [`rumors`] makes it
*hard* to implement any of these, or any other application-level functionality
you might desire, consider [filing an
issue](https://github.com/oxidecomputer/rumors/issues/new) to share what you
wish was better!

Thanks for reading along, and I hope you enjoy [the library](rumors).

*/
pub use crate as next;
