//! Per-object request accounting and an inclusive native IME owner boundary.
//! A reply need not match the latest cursor/purpose commit. Only a reply from
//! before a committed disable/enable boundary belongs to an obsolete owner.
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct CommitFence(Mutex<State>);

#[derive(Default)]
struct State {
    commits: u64,
    floor: u64,
    generation: u64,
    enabled: bool,
    exhausted: bool,
}

pub(super) struct BatchOwner {
    pub generation: u64,
    pub accepted: bool,
}

impl CommitFence {
    /// Keep accounting and the actual protocol request in the same order even
    /// when window setters and Wayland dispatch run on different threads.
    /// This mutex never calls into a window or the pending-text mutex.
    pub fn commit(&self, owner: Option<bool>, send: impl FnOnce()) {
        let mut state = self.0.lock().unwrap();
        if let Some(next) = state.commits.checked_add(1) {
            state.commits = next;
        } else {
            state.exhausted = true;
        }
        if let Some(enabled) = owner {
            state.enabled = enabled;
            state.floor = state.commits;
            if let Some(next) = state.generation.checked_add(1) {
                state.generation = next;
            } else {
                state.exhausted = true;
            }
        }
        send();
    }

    pub fn generation(&self) -> u64 {
        self.0.lock().unwrap().generation
    }

    pub fn batch_owner(&self, serial: u32) -> BatchOwner {
        let state = self.0.lock().unwrap();
        // Lift the wire serial to its most recent occurrence at or before our
        // request count. This handles u32 wrap without an equality-to-current
        // check or signed half-range cutoff for a long-lived active owner.
        let age = (state.commits as u32).wrapping_sub(serial) as u64;
        let count = state.commits.checked_sub(age);
        BatchOwner {
            generation: state.generation,
            accepted: !state.exhausted
                && state.enabled
                && count.is_some_and(|count| count >= state.floor),
        }
    }
}

/// A payload buffered before a local owner change must not be paid for by a
/// later valid done, including when the old done has not arrived yet.
#[derive(Default)]
pub(super) struct PendingOwner(Option<u64>);

impl PendingOwner {
    pub fn begin(&mut self, generation: u64) -> bool {
        self.0.replace(generation) != Some(generation)
    }
    pub fn matches(&self, generation: u64) -> bool {
        self.0.map_or(true, |pending| pending == generation)
    }
    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_owner_older_reply_is_valid_after_cursor_and_purpose_commits() {
        let fence = CommitFence::default();
        fence.commit(Some(true), || {});
        for _ in 0..10 {
            fence.commit(None, || {});
        }
        assert!(fence.batch_owner(1).accepted);
        assert!(fence.batch_owner(5).accepted);
        assert!(fence.batch_owner(11).accepted);
        assert!(!fence.batch_owner(12).accepted);
    }

    #[test]
    fn owner_floor_is_inclusive_and_disabled_replies_cannot_commit() {
        let fence = CommitFence::default();
        fence.commit(Some(true), || {});
        for _ in 0..4 {
            fence.commit(None, || {});
        }
        fence.commit(Some(false), || {}); // 6
        assert!(!fence.batch_owner(5).accepted);
        assert!(!fence.batch_owner(6).accepted);
        fence.commit(Some(true), || {}); // 7
        for _ in 0..4 {
            fence.commit(None, || {});
        }
        assert!(!fence.batch_owner(5).accepted);
        assert!(!fence.batch_owner(6).accepted);
        assert!(fence.batch_owner(7).accepted);
        assert!(fence.batch_owner(11).accepted);
    }

    #[test]
    fn serial_wrap_retains_older_current_owner_replies_and_fences_old_owner() {
        let fence = CommitFence::default();
        fence.0.lock().unwrap().commits = u32::MAX as u64 - 2;
        fence.commit(Some(true), || {}); // MAX-1
        fence.commit(None, || {}); // MAX
        fence.commit(None, || {}); // 0
        fence.commit(None, || {}); // 1
        assert!(fence.batch_owner(u32::MAX - 1).accepted);
        assert!(fence.batch_owner(0).accepted);
        fence.commit(Some(false), || {}); // 2
        fence.commit(Some(true), || {}); // 3
        assert!(!fence.batch_owner(u32::MAX).accepted);
        assert!(!fence.batch_owner(1).accepted);
        assert!(fence.batch_owner(3).accepted);
    }

    #[test]
    fn long_active_epoch_does_not_use_a_signed_half_range_cutoff() {
        let fence = CommitFence::default();
        fence.commit(Some(true), || {});
        fence.0.lock().unwrap().commits = (1u64 << 31) + 20;
        assert!(fence.batch_owner(1).accepted);
    }

    #[test]
    fn pending_payload_cannot_cross_owner_change_or_survive_invalid_batch() {
        let fence = CommitFence::default();
        let mut pending = PendingOwner::default();
        fence.commit(Some(true), || {});
        let old = fence.generation();
        assert!(pending.begin(old));
        assert!(!pending.begin(old));
        fence.commit(Some(false), || {});
        fence.commit(Some(true), || {});
        assert!(!pending.matches(fence.generation()));
        assert!(!fence.batch_owner(1).accepted);
        pending.clear();
        assert!(pending.begin(fence.generation()));
        assert!(pending.matches(fence.batch_owner(3).generation));
    }

    #[test]
    fn owner_boundary_at_wire_zero_is_inclusive_after_wrap() {
        let fence = CommitFence::default();
        fence.0.lock().unwrap().commits = u32::MAX as u64;
        fence.commit(Some(true), || {});
        assert!(!fence.batch_owner(u32::MAX).accepted);
        assert!(fence.batch_owner(0).accepted);
    }

    #[test]
    fn concurrent_request_groups_keep_the_owner_floor_in_wire_order() {
        use std::sync::Arc;
        let fence = Arc::new(CommitFence::default());
        let wire = Arc::new(Mutex::new(Vec::new()));
        let mut threads = Vec::new();
        for sender in 0..2 {
            let fence = fence.clone();
            let wire = wire.clone();
            threads.push(std::thread::spawn(move || {
                for index in 0..500 {
                    let owner = (index % 3 == 0).then_some((index + sender) % 2 == 0);
                    fence.commit(owner, || wire.lock().unwrap().push(owner));
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let wire = wire.lock().unwrap();
        let (index, enabled) = wire
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, owner)| owner.map(|value| (i, value)))
            .unwrap();
        let state = fence.0.lock().unwrap();
        assert_eq!(state.commits, wire.len() as u64);
        assert_eq!(state.floor, index as u64 + 1);
        assert_eq!(state.enabled, enabled);
    }

    #[test]
    fn unenabled_and_exhausted_objects_fail_closed() {
        let fence = CommitFence::default();
        assert!(!fence.batch_owner(0).accepted);
        fence.0.lock().unwrap().commits = u64::MAX;
        fence.commit(Some(true), || {});
        assert!(!fence.batch_owner(u32::MAX).accepted);
    }
}
