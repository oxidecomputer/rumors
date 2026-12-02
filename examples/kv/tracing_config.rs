pub use crate::cli as prev;

/**

Throughout this tutorial, we've used [`tracing`] to issue information about what
and how our application is doing. When we go to run the application, we set up
`tracing` to output based on an environment-variable-configured set of filters
with sensible defaults regarding terminal color.

*/
use std::env;
use std::io::{self, IsTerminal};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;

pub fn trace_to_stderr() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .with_writer(io::stderr)
        .with_ansi(
            io::stderr().is_terminal()
                && env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        )
        .init();
}

pub use crate::run as next;
