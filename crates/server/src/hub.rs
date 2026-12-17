//! Tells connected devices that a vault changed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Files changed, the vault is now at this sequence number.
    Change { seq: i64 },
    /// The list of shared notes changed.
    Shares,
}

#[derive(Clone, Default)]
pub struct Hub {
    vaults: Arc<Mutex<HashMap<String, broadcast::Sender<Event>>>>,
}

impl Hub {
    pub fn subscribe(&self, vault_id: &str) -> broadcast::Receiver<Event> {
        let mut vaults = self.vaults.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        vaults
            .entry(vault_id.to_owned())
            .or_insert_with(|| broadcast::channel(64).0)
            .subscribe()
    }

    pub fn publish(&self, vault_id: &str, event: Event) {
        let mut vaults = self.vaults.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sender) = vaults.get(vault_id) {
            // An error means nobody is listening any more.
            if sender.send(event).is_err() {
                vaults.remove(vault_id);
            }
        }
    }
}
