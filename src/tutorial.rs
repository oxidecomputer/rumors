// The majority of this module's documentation is rendered at build-time from
// the literate `examples/kv` tutorial example.

//! A practical guide: using `rumors` to build an eventually-consistent
//! replicated KV store.

//!
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/0.md"))]
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/line-count.txt"))]
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/1.md"))]
//!

/*!

# How to read this tutorial

The rest of this document is a kind of "literate Rust program": each code block
progressively builds on the prior, so that any prefix of the tutorial will
compile on its own, depending only on things we've already discussed. We'll
`use` new dependencies right when we need them, in-line with the rest of the
code.

The only exception is `fn main() {}`, which we'll unveil at the bottom of the
tutorial, but which -- in order to compile your code -- you will need defined
from the get-go. So, if you want to follow along, you'll start with a `main.rs`
which looks like this:

```rust
// Follow the tutorial here...

fn main() {} // <-- Replace this at the very end!
```

When we finish building the application, your final step will be to replace that
`main()` stub with the *actual* main function which runs the key-value store,
using everything we've built above it.

You can also follow the same tutorial in [this crate's `kv`
example](https://github.com/oxidecomputer/rumors/tree/main/examples/kv), which
presents the same project split into hierarchical Rust modules, rather than this
tutorial's presentation as one flat file. The two are otherwise entirely
identical: `cargo run --example kv` runs precisely the code you'll read (and
write!) below.

*/

//!
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/2.md"))]
//!
// Cargo leaves a subdirectory holding a `Cargo.toml` out of a package, which
// would drop the example from the published crate, so its manifest goes by
// another name in the source.
//! ```toml
#![doc = include_str!("../examples/kv/Cargo.toml.template")]
//! ```
//!
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/3.md"))]
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/line-count.txt"))]
#![doc = include_str!(concat!(env!("OUT_DIR"), "/tutorial/4.md"))]

// The prose comes from the kv example, where `rumors` is a dependency whose
// items the code imports, so its intra-doc links name `rumors` and the
// imported items as the example does. The build script writes the example's
// top-level imports, with `rumors` bound to this crate, so those links resolve
// here as they do there; only rustdoc reads the links. The `tutorial` feature
// turns on every crate the example imports for these imports to name.
#[cfg(doc)]
include!(concat!(env!("OUT_DIR"), "/tutorial/imports.rs"));
