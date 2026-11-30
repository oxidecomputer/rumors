use rumors::{FileBookmark, Peer, TokioBlocking};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::table::{Table, Update};

/// ## A replica is a table, plus a way to send updates
#[derive(Clone)]
pub struct Replica {
    pub peer: Peer<Update, FileBookmark<TokioBlocking>>,
    table: watch::Sender<Table>,
    pub stop: CancellationToken,
}

impl Replica {
    pub fn new(peer: Peer<Update, FileBookmark<TokioBlocking>>, stop: CancellationToken) -> Self {
        Self {
            peer,
            table: watch::Sender::new(Table::default()),
            stop,
        }
    }
}

/// ## Updating the replica, and keeping it up to date
///
/// ### Keeping up to date with every update
mod keep_updated;

/// ### Sending local updates
mod update;

/// ### Reading the current state
mod read;
