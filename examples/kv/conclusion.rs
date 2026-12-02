pub use crate::run as prev;
/**

In only <!-- line count --> lines of idiomatic Rust, we've created an
eventually-consistent replicated key-value store. While there are still nuances
we needed to work out within our application code itself, [`rumors`] solved the
hardest part for us: delivering our application's messages in such a manner that
we can synchronize our state.

Before you take this example into production, I leave you with some exercises
for the reader:

- How should authentication work with more fine-grained and revocable
  authorization tokens than our self-signed credentials?

- What about adding rate-limiting for the HTTP API? Pagination?

- Could values be given a TTL, and how would that be enforced consistently, given
  that there might be disagreement about wall-clock time between nodes?

- Can we change the underlying model from a simple key-value store to some
  other data structure?

If you are experimenting with this example and find that [`rumors`] makes it
*hard* to implement any of these, or any other application-level functionality,
consider [filing an issue](https://github.com/oxidecomputer/rumors/issues/new)
to share what you wish was better!

Thanks for reading along, and I hope you enjoy the library.

*/
pub use crate as next;
