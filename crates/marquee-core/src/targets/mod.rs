//! Version target service (`TargetService`) and instance-owned per-target lock registry.
//!
//! Owns `TargetService` wiring, `TargetLockRegistry` / `TargetLockGuard`, and submodule re-exports
//! (`crud`, `bulk`, `delete`, `exclusions`, `files`, `monitoring`, `quick_add`, `relocation`).
//! Does *not* own catalog metadata CRUD (`catalog`) or routing rule storage (`routing`).
//! Invariants: `TargetLockRegistry` acquires multi-target locks in strictly ascending ID order to
//! prevent deadlocks and drops idle weak entries without global state; Core never imports sidecars.

mod batch_read;
mod bulk;
mod crud;
mod delete;
mod exclusions;
mod files;
mod monitoring;
mod quick_add;
mod relocation;
mod types;
mod validation;

pub use quick_add::{QuickAddMediaInput, QuickAddMediaResult};
pub use relocation::TargetMoveJobHandler;
pub(crate) use relocation::remap_folder_path_for_dest_root;
pub(crate) use validation::{LexicalRootKind, split_lexical_path};
pub use types::*;
pub use validation::sanitize_default_folder_name;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use marquee_db::DbPools;
use marquee_domain::VersionTargetId;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::config_store::ConfigStore;
use crate::events::EventBus;
use crate::jobs::JobEngine;
use crate::quality::QualityService;
use crate::routing::RoutingService;

pub const JOB_TARGET_MOVE: &str = "target_move";

pub(super) const MAX_BATCH_INPUT: usize = 500;
pub(super) const CUTOFF_RECOMPUTE_CHUNK_SIZE: usize = 25;

/// Instance-owned per-target async lock registry preventing concurrent
/// relocations and target scans from racing on the same version target(s).
#[derive(Debug, Default)]
pub struct TargetLockRegistry {
    locks: Mutex<HashMap<i64, Weak<AsyncMutex<()>>>>,
}

/// RAII guard holding one or more per-target locks in ascending ID order.
pub struct TargetLockGuard {
    _guards: Vec<OwnedMutexGuard<()>>,
}

impl TargetLockRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_or_create(&self, target_id: i64) -> Arc<AsyncMutex<()>> {
        let mut map = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = map.get(&target_id).and_then(Weak::upgrade) {
            return existing;
        }
        if map.len() >= 128 {
            map.retain(|_, weak| weak.strong_count() > 0);
        }
        let mutex = Arc::new(AsyncMutex::new(()));
        map.insert(target_id, Arc::downgrade(&mutex));
        mutex
    }

    /// Acquire the exclusive lock for a single version target.
    pub async fn lock_target(&self, target_id: VersionTargetId) -> TargetLockGuard {
        let mutex = self.get_or_create(target_id.as_i64());
        let guard = mutex.lock_owned().await;
        TargetLockGuard {
            _guards: vec![guard],
        }
    }

    /// Acquire exclusive locks for multiple targets in strictly ascending,
    /// deduplicated ID order to prevent AB/BA deadlocks.
    pub async fn lock_targets(
        &self,
        target_ids: impl IntoIterator<Item = VersionTargetId>,
    ) -> TargetLockGuard {
        let mut ids: Vec<i64> = target_ids.into_iter().map(VersionTargetId::as_i64).collect();
        ids.sort_unstable();
        ids.dedup();
        let mutexes: Vec<Arc<AsyncMutex<()>>> =
            ids.into_iter().map(|id| self.get_or_create(id)).collect();
        let mut guards = Vec::with_capacity(mutexes.len());
        for m in mutexes {
            guards.push(m.lock_owned().await);
        }
        TargetLockGuard { _guards: guards }
    }
}

use crate::artwork::ArtworkService;
use crate::hooks::{FileLifecycleHook, TargetLifecycleHook};

#[derive(Clone)]
pub struct TargetService {
    pub(super) db: DbPools,
    pub(super) config_store: ConfigStore,
    pub(super) quality: QualityService,
    pub(super) events: EventBus,
    pub(super) routing: Option<RoutingService>,
    pub(super) jobs: Option<JobEngine>,
    pub(super) artwork: Option<ArtworkService>,
    pub(super) target_locks: Arc<TargetLockRegistry>,
    pub(super) target_hooks: Vec<Arc<dyn TargetLifecycleHook>>,
    pub(super) file_hooks: Vec<Arc<dyn FileLifecycleHook>>,
}

impl TargetService {
    pub fn new(
        db: DbPools,
        quality: QualityService,
        config_store: ConfigStore,
        events: EventBus,
    ) -> Self {
        Self {
            db,
            config_store,
            quality,
            events,
            routing: None,
            jobs: None,
            artwork: None,
            target_locks: Arc::new(TargetLockRegistry::new()),
            target_hooks: Vec::new(),
            file_hooks: Vec::new(),
        }
    }

    pub fn with_routing(mut self, routing: RoutingService) -> Self {
        self.routing = Some(routing);
        self
    }

    pub fn with_jobs(mut self, jobs: JobEngine) -> Self {
        self.jobs = Some(jobs);
        self
    }

    pub fn with_artwork(mut self, artwork: ArtworkService) -> Self {
        self.artwork = Some(artwork);
        self
    }

    pub fn with_target_locks(mut self, target_locks: Arc<TargetLockRegistry>) -> Self {
        self.target_locks = target_locks;
        self
    }

    pub fn with_target_hook(mut self, hook: Arc<dyn TargetLifecycleHook>) -> Self {
        self.target_hooks.push(hook);
        self
    }

    pub fn with_file_hook(mut self, hook: Arc<dyn FileLifecycleHook>) -> Self {
        self.file_hooks.push(hook);
        self
    }

    pub fn target_locks(&self) -> Arc<TargetLockRegistry> {
        Arc::clone(&self.target_locks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn target_lock_registry_serializes_same_target_and_orders_multi_locks() {
        let registry = Arc::new(TargetLockRegistry::new());
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        // Acquire (20, 10) and (10, 20) concurrently — sorted ordering guarantees zero deadlock
        // and mutual exclusion on overlapping targets.
        let r1 = Arc::clone(&registry);
        let a1 = Arc::clone(&active);
        let m1 = Arc::clone(&max_seen);
        let t1 = tokio::spawn(async move {
            let _g = r1
                .lock_targets([VersionTargetId::new(20), VersionTargetId::new(10)])
                .await;
            let cur = a1.fetch_add(1, Ordering::SeqCst) + 1;
            m1.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            a1.fetch_sub(1, Ordering::SeqCst);
        });

        let r2 = Arc::clone(&registry);
        let a2 = Arc::clone(&active);
        let m2 = Arc::clone(&max_seen);
        let t2 = tokio::spawn(async move {
            let _g = r2
                .lock_targets([VersionTargetId::new(10), VersionTargetId::new(20)])
                .await;
            let cur = a2.fetch_add(1, Ordering::SeqCst) + 1;
            m2.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            a2.fetch_sub(1, Ordering::SeqCst);
        });

        t1.await.unwrap();
        t2.await.unwrap();
        assert_eq!(max_seen.load(Ordering::SeqCst), 1);

        // Verify weak entries drop cleanly once guards are released.
        for id in 0..160 {
            let _g = registry.lock_target(VersionTargetId::new(id)).await;
        }
        let map_len = registry.locks.lock().unwrap().len();
        assert!(
            map_len < 128,
            "idle weak lock entries should be pruned (len={map_len})"
        );
    }
}
