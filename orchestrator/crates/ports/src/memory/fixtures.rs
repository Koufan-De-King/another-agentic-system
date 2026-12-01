use orch_cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use jiff::{SignedDuration, Timestamp};
use orch_core::Releases;
use uuid::Uuid;

use crate::{Clock, IdGen};

/// A settable clock. Clones share the same time.
#[derive(Debug, Clone)]
pub struct FixedClock(Arc<Cell<Timestamp>>);

impl FixedClock {
    /// A clock frozen at `at`.
    pub fn new(at: Timestamp) -> Self {
        FixedClock(Arc::new(Cell::new(at)))
    }

    /// Moves the clock forward.
    pub fn advance(&self, by: std::time::Duration) {
        self.0.with(|now| {
            if let Ok(next) = now.checked_add(SignedDuration::try_from(by).unwrap_or_default()) {
                *now = next;
            }
        })
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0.get()
    }
}

/// Deterministic, increasing ids (`00000000-0000-7000-8000-<counter>`). Clones share the counter.
#[derive(Debug, Clone, Default)]
pub struct SeqIds(Arc<AtomicU64>);

impl IdGen for SeqIds {
    fn new_id(&self) -> Uuid {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0000 | u128::from(n))
    }

    /// Deterministic, and distinct from every other draw of the same clones: the counter, as
    /// big-endian bytes after a fixed tag. Tests that want to know a link build it from this.
    fn new_token_bytes(&self) -> [u8; 16] {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        (0x5eed_0000_0000_0000_0000_0000_0000_0000_u128 | u128::from(n)).to_be_bytes()
    }
}

/// Releases as advertised by a release-channels agent card: channels `stable` and `staging`.
pub fn sample_releases() -> Releases {
    Releases {
        default_channel: "stable".to_owned(),
        channels: BTreeMap::from([
            ("stable".to_owned(), "rev-1".to_owned()),
            ("staging".to_owned(), "rev-2".to_owned()),
        ]),
        revisions: Some(vec!["rev-1".to_owned(), "rev-2".to_owned()]),
    }
}
