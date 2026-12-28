//! `status.resident`: which profile the runtime holds, and since when (REQ-PRX-015/AC1,
//! INV-18). Each end of a main instance starts a new epoch. A load says in which epoch it began,
//! so a load that ends after its instance has gone records nothing.
use super::wire::WireEvent;
use std::sync::{Mutex, MutexGuard};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resident {
    pub profile: Option<String>,
    pub since: Option<String>,
}

#[derive(Default)]
struct At {
    epoch: u64,
    held: Resident,
}

pub struct ResidentSlot {
    at: Mutex<At>,
    events: broadcast::Sender<WireEvent>,
}

impl ResidentSlot {
    pub fn new(events: broadcast::Sender<WireEvent>) -> Self {
        ResidentSlot {
            at: Mutex::default(),
            events,
        }
    }

    fn lock(&self) -> MutexGuard<'_, At> {
        self.at.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self) -> Resident {
        self.lock().held.clone()
    }

    /// Taken before a load begins, and given back to `loaded` when it has ended.
    pub fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// A load of `profile` that began in `epoch` succeeded.
    pub fn loaded(&self, epoch: u64, profile: &str) {
        self.write(epoch, profile, false);
    }

    /// `profile` was found resident, not loaded now: an old `since` stays.
    pub fn found(&self, epoch: u64, profile: &str) {
        self.write(epoch, profile, true);
    }

    fn write(&self, epoch: u64, profile: &str, keep_since: bool) {
        let mut at = self.lock();
        let same = at.held.profile.as_deref() == Some(profile);
        if at.epoch != epoch || (keep_since && same) {
            return;
        }
        hold(&mut at, profile);
        self.say(Some(profile.to_string()));
    }

    /// As `loaded` in the current epoch, for a producer whose event the hub passes on itself.
    pub(super) fn put(&self, profile: &str) {
        hold(&mut self.lock(), profile);
    }

    /// The runtime holds no model now; it goes on running.
    pub fn clear(&self) {
        self.drop_held(&mut self.lock());
    }

    /// The instance has ended: it holds nothing, and what still loads into it records nothing.
    pub fn end(&self) {
        let mut at = self.lock();
        at.epoch += 1;
        self.drop_held(&mut at);
    }

    /// After a load that failed: what was resident stays only while the runtime lists it.
    pub fn keep_if_listed(&self, listed: &[String]) {
        let mut at = self.lock();
        if at
            .held
            .profile
            .as_ref()
            .is_some_and(|p| !listed.contains(p))
        {
            self.drop_held(&mut at);
        }
    }

    fn drop_held(&self, at: &mut At) {
        if std::mem::take(&mut at.held).profile.is_some() {
            self.say(None);
        }
    }

    /// Sent under the lock, so that the events are in the order of the writes.
    fn say(&self, profile: Option<String>) {
        // ignored: Err only means no client is subscribed right now
        let _ = self.events.send(WireEvent::ActiveModel { profile });
    }
}

fn hold(at: &mut At, profile: &str) {
    at.held = Resident {
        profile: Some(profile.to_string()),
        since: Some(jiff::Timestamp::now().to_string()),
    };
}

#[cfg(test)]
mod tests {
    use super::ResidentSlot;

    fn slot() -> (
        ResidentSlot,
        tokio::sync::broadcast::Receiver<super::WireEvent>,
    ) {
        let (tx, rx) = tokio::sync::broadcast::channel(8);
        (ResidentSlot::new(tx), rx)
    }

    #[test]
    fn a_load_that_outlived_its_instance_records_nothing() {
        let (slot, mut events) = slot();
        let epoch = slot.epoch();
        slot.end();
        slot.loaded(epoch, "A");
        assert_eq!(slot.get().profile, None);
        assert!(events.try_recv().is_err(), "nothing was said");
    }

    #[test]
    fn finding_the_resident_model_again_keeps_its_since() {
        let (slot, mut events) = slot();
        slot.loaded(slot.epoch(), "A");
        let since = slot.get().since;
        slot.found(slot.epoch(), "A");
        assert_eq!(slot.get().since, since);
        assert!(events.try_recv().is_ok());
        assert!(events.try_recv().is_err(), "one event for one change");
    }
}
