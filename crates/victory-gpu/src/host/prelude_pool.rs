use super::{Host, Prelude, host, lazy_prelude, staggered_allocator_birth};
use std::sync::{Mutex, OnceLock};

const IDLE_LIMIT: usize = 128;

/// A prelude paired with the `now_ms()` timestamp its command allocator was
/// created or last refreshed (`VICTORY_ALLOCATOR_TRIM=1`, skornuta GPL-3.0).
pub(super) type DatedPrelude = (Prelude, u64);

struct IdlePrelude(DatedPrelude);

// SAFETY: D3D12 objects are free-threaded. No list owns an idle prelude.
unsafe impl Send for IdlePrelude {}

pub(super) struct Pool(Mutex<Vec<IdlePrelude>>);

pub(super) static IDLE: Pool = Pool(Mutex::new(Vec::new()));

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_PRELUDE_POOL").is_some_and(|v| v == "1"))
}

impl Pool {
    fn take(&self) -> Option<DatedPrelude> {
        let idle = self.0.lock().unwrap_or_else(|e| e.into_inner()).pop();
        if let Some(IdlePrelude(prelude)) = idle {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::info!("reused a state prelude (VICTORY_PRELUDE_POOL)"));
            Some(prelude)
        } else {
            host().and_then(Host::make_prelude).map(|p| (p, staggered_allocator_birth()))
        }
    }

    fn give(&self, prelude: DatedPrelude) {
        let mut idle = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < IDLE_LIMIT {
            idle.push(IdlePrelude(prelude));
        }
    }
}

pub(super) enum Slot {
    Owned(Mutex<Option<DatedPrelude>>),
    Pooled(Mutex<Option<DatedPrelude>>),
}

impl Slot {
    pub(super) fn new(owner: &Host) -> Self {
        let lazy = lazy_prelude();
        if lazy && enabled() {
            return Self::Pooled(Mutex::new(None));
        }
        let initial = if !lazy {
            owner.make_prelude().map(|p| (p, staggered_allocator_birth()))
        } else {
            None
        };
        Self::Owned(Mutex::new(initial))
    }

    pub(super) fn record<T>(&self, pool: &Pool, record: impl FnOnce(&mut DatedPrelude) -> T) -> Option<T> {
        match self {
            Self::Owned(owned) => {
                let mut held = owned.lock().unwrap_or_else(|e| e.into_inner());
                if held.is_none() {
                    *held = host().and_then(Host::make_prelude).map(|p| (p, staggered_allocator_birth()));
                }
                held.as_mut().map(record)
            }
            Self::Pooled(held) => {
                let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
                if held.is_none() {
                    *held = pool.take();
                }
                held.as_mut().map(record)
            }
        }
    }

    /// Called after the list's previous submission has finished and it has reset.
    pub(super) fn recycle(&self, pool: &Pool) {
        if let Self::Pooled(held) = self {
            let prelude = held.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(prelude) = prelude {
                pool.give(prelude);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn a_held_prelude_becomes_available_only_after_recycling() {
        if host().is_none() {
            return;
        }
        let pool = Pool(Mutex::new(Vec::new()));
        let first = Slot::Pooled(Mutex::new(None));
        let second = Slot::Pooled(Mutex::new(None));
        let allocator = |((allocator, _), _): &mut DatedPrelude| allocator.as_raw() as usize;
        let held = first.record(&pool, allocator).unwrap();
        assert_eq!(first.record(&pool, allocator), Some(held));
        let other = second.record(&pool, allocator).unwrap();
        assert_ne!(other, held);
        first.recycle(&pool);
        let third = Slot::Pooled(Mutex::new(None));
        assert_eq!(third.record(&pool, allocator), Some(held));
    }
}
