use crate::memory_graph::MemoryGraph;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
use tokio::sync::watch;

// === Graph Cache ===

struct GraphCacheEntry {
    graph: Arc<MemoryGraph>,
    stamp: Option<(Option<SystemTime>, u64)>,
}

struct InFlightWarm {
    generation: u64,
    tx: watch::Sender<bool>,
}

struct GraphCache {
    entries: HashMap<PathBuf, GraphCacheEntry>,
    in_flight_warm: HashMap<PathBuf, InFlightWarm>,
    next_generation: u64,
}

impl GraphCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            in_flight_warm: HashMap::new(),
            next_generation: 1,
        }
    }
}

/// Panic-safe RAII owner for a deduplicated in-flight disk warm-up slot.
/// Calling [`WarmGuard::finish`] or dropping the guard notifies all waiting
/// subscribers via the watch channel so no waiter can ever hang or miss a
/// wake-up.
pub(super) struct WarmGuard {
    path: PathBuf,
    generation: u64,
    finished: bool,
}

impl WarmGuard {
    fn new(path: PathBuf, generation: u64) -> Self {
        Self {
            path,
            generation,
            finished: false,
        }
    }

    pub(super) fn finish(mut self) {
        self.finished = true;
        finish_warm_generation(&self.path, self.generation);
    }
}

impl Drop for WarmGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            finish_warm_generation(&self.path, self.generation);
        }
    }
}

pub(super) enum WarmClaim {
    /// Cache already contains a fresh graph matching disk `(mtime, byte_len)`.
    AlreadyWarm(Arc<MemoryGraph>),
    /// Caller owns the single in-flight disk load for `path`; calling
    /// [`WarmGuard::finish`] or dropping the guard wakes every subscriber.
    Claimed(WarmGuard),
    /// Another task is already loading `path`. Because the watch receiver is
    /// subscribed while holding `GRAPH_CACHE`, `rx.wait_for(|&done| done)`
    /// observes completion immediately even if `finish_warm` runs before the
    /// caller reaches `.await`.
    InFlight(watch::Receiver<bool>),
}

static GRAPH_CACHE: OnceLock<Mutex<GraphCache>> = OnceLock::new();

fn graph_cache() -> &'static Mutex<GraphCache> {
    GRAPH_CACHE.get_or_init(|| Mutex::new(GraphCache::new()))
}

fn graph_stamp(path: &PathBuf) -> Option<(Option<SystemTime>, u64)> {
    let Ok(meta) = std::fs::metadata(path) else {
        return None;
    };
    let modified = match meta.modified() {
        Ok(ts) => Some(ts),
        Err(err) => {
            crate::logging::debug(&format!(
                "memory cache mtime unavailable for {}: {err}",
                path.display()
            ));
            None
        }
    };
    Some((modified, meta.len()))
}

/// Zero-copy Arc lookup for read-only recall paths (avoids cloning 1+ MB
/// project memory graphs on every turn). Validates both mtime and byte length
/// so rapid same-tick writes invalidate reliably.
pub(super) fn cached_graph_arc(path: &PathBuf) -> Option<Arc<MemoryGraph>> {
    let stamp = graph_stamp(path);
    let Ok(cache) = graph_cache().lock() else {
        return None;
    };
    let entry = cache.entries.get(path)?;
    if entry.stamp == stamp {
        Some(Arc::clone(&entry.graph))
    } else {
        None
    }
}

pub(super) fn cached_graph(path: &PathBuf) -> Option<MemoryGraph> {
    cached_graph_arc(path).map(|arc| (*arc).clone())
}

pub(super) fn cache_graph_arc(path: PathBuf, graph: Arc<MemoryGraph>) {
    let stamp = graph_stamp(&path);
    if let Ok(mut cache) = graph_cache().lock() {
        cache
            .entries
            .insert(path, GraphCacheEntry { graph, stamp });
    }
}

pub(super) fn cache_graph(path: PathBuf, graph: &MemoryGraph) {
    cache_graph_arc(path, Arc::new(graph.clone()));
}

/// Claim a deduplicated cold-load slot or subscribe to an in-flight warm load.
pub(super) fn claim_warm_or_subscribe(path: &PathBuf) -> WarmClaim {
    let stamp = graph_stamp(path);
    let Ok(mut cache) = graph_cache().lock() else {
        return WarmClaim::Claimed(WarmGuard::new(path.clone(), 0));
    };
    if let Some(entry) = cache.entries.get(path)
        && entry.stamp == stamp
    {
        return WarmClaim::AlreadyWarm(Arc::clone(&entry.graph));
    }
    if let Some(in_flight) = cache.in_flight_warm.get(path) {
        return WarmClaim::InFlight(in_flight.tx.subscribe());
    }
    let generation = cache.next_generation;
    cache.next_generation = cache.next_generation.wrapping_add(1).max(1);
    let (tx, _rx) = watch::channel(false);
    cache
        .in_flight_warm
        .insert(path.clone(), InFlightWarm { generation, tx });
    WarmClaim::Claimed(WarmGuard::new(path.clone(), generation))
}

fn finish_warm_generation(path: &PathBuf, generation: u64) {
    let tx = match graph_cache().lock() {
        Ok(mut cache) => {
            let matches = cache
                .in_flight_warm
                .get(path)
                .is_some_and(|entry| entry.generation == generation);
            if matches {
                cache.in_flight_warm.remove(path).map(|entry| entry.tx)
            } else {
                None
            }
        }
        Err(_) => None,
    };
    if let Some(tx) = tx
        && let Err(err) = tx.send(true)
    {
        crate::logging::debug(&format!(
            "memory cache warm notify skipped (no active waiters): {err}"
        ));
    }
}

#[cfg(test)]
pub(super) fn invalidate_cached_graph_for_test(path: &PathBuf) {
    if let Ok(mut cache) = graph_cache().lock() {
        cache.entries.remove(path);
    }
}
