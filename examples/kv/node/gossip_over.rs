use std::io;

use anyhow::Result;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use rumors::error::DataLoss;
use rumors::{Network, Participant};
use tokio::time::timeout;

use crate::node::seed::GOSSIP_TIMEOUT;

use super::Node;

impl Node {
    pub async fn gossip_over(
        &self,
        mut read: impl AsyncBufRead + Unpin + Send,
        mut write: impl AsyncWrite + Unpin + Send,
    ) -> Result<()> {
        async fn remote_spoke(read: &mut (impl AsyncBufRead + Unpin)) -> io::Result<bool> {
            Ok(!read.fill_buf().await?.is_empty())
        }

        let replica = tokio::select! {
            Some(replica) = self.wait_for_replica() => Some(replica),
            spoke = remote_spoke(&mut read) => match spoke? {
                true => Some(self.join(&mut read, &mut write).await?),
                false => None,
            },
            () = self.stop.cancelled() => None,
        };

        if let Some(replica) = replica
            && let Err(error) = replica.peer.gossip(&mut read, &mut write).await
        {
            match error.yielding_peer(DataLoss::Forbid) {
                Some(Participant::Remote) => { /* remote yields to local */ }
                Some(Participant::Local) => self.discard_if_empty(replica.peer.network()).await,
                None => return Err(error.into()),
            }
        }

        timeout(GOSSIP_TIMEOUT, write.shutdown()).await??;
        Ok(())
    }

    async fn discard_if_empty(&self, network: Network) {
        let current = self.current.lock().await;
        let replica = current.borrow().clone();
        if let Some(replica) = replica
            && replica.peer.network() == network
            && replica.peer.snapshot().latest().is_empty()
        {
            current.send_replace(None);
            replica.stop.cancel();
        }
    }
}

#[cfg(test)]
mod tests;
