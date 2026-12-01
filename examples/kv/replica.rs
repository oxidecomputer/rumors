pub use crate::table as prev;

use rumors::{FileBookmark, Peer, TokioBlocking};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::table::{Table, Update};

/// ## A replica is a table, plus a way to send updates

#[derive(Debug, Clone)]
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

use futures::StreamExt;

/// ## Updating the replica, and keeping it up to date

/// ### Keeping up to date with every update
impl Replica {
    pub async fn keep_updated(self) {
        let mut updates = self.peer.causal_messages();
        while let Some(Some((version, update))) =
            self.stop.run_until_cancelled(updates.next()).await
        {
            self.table.send_modify(|table| {
                if let Some(obsolete) = table.update(version, &update) {
                    self.peer.redact(&obsolete);
                }
            });
        }
    }
}

use rumors::error::EncodeError;

/// ### Sending local updates
impl Replica {
    pub async fn update(&self, updates: &[Update]) -> Result<(), EncodeError> {
        if let Some(sent) = self.peer.send_all(updates.iter().cloned())? {
            let mut table = self.table.subscribe();
            let applied = table.wait_for(|table| sent <= table.applied);
            self.stop.run_until_cancelled(applied).await;
        }
        Ok(())
    }
}

use std::collections::BTreeMap;

use crate::table::{Key, Value};

/// ### Reading the current state
impl Replica {
    pub fn get(&self, key: &Key) -> Option<Value> {
        self.table.borrow().get(key).cloned()
    }

    pub fn entries(&self) -> BTreeMap<Key, Value> {
        self.table
            .borrow()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

pub use crate::node as next;
