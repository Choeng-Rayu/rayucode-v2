use crate::memory_graph::MemoryGraph;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
use tokio::sync::Notify;

// === Graph Cache ===

struct GraphCacheEntry {
    graph: Arc<MemoryGraph>,
    stamp: Option<(Option<SystemTime>, u64)>,
}

struct GraphCache {
    entries: HashMap<PathBuf, GraphCacheEntry>,
    in_flight_warm: HashMap<PathBuf, Arc<Notify>>,
}

impl GraphCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            in_flight_warm: HashMap::new(),
        }
    }
}

pub(super) enum WarmClaim {
    /// Cache already contains a fresh graph matching disk `(mtime, byte_len)`.
    AlreadyWarm(Arc<MemoryGraph>),
    /// Caller owns the single in-flight disk load for `path` and must call
    /// [`finish_warm`] when done.
    Claimed,
    /// Another task is already loading `path`; await this `Notify` up to the
    /// remaining cold deadline instead of parsing the same file twice.
    InFlight(Arc<Notify>),
}

static GRAPH_CACHE: OnceLock<Mutex<GraphCache>> = OnceLock::new();

fn graph_cache() -> &'static Mutex<GraphCache> {
    GRAPH_CACHE.get_or_init(|| Mutex::new(GraphCache::new()))
}

fn graph_stamp(path: &PathBuf) -> Option<(Option<SystemTime>, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// Zero-copy Arc lookup for read-only recall paths (avoids cloning 1+ MB
/// project memory graphs on every turn). Validates both mtime and byte length
/// so rapid same-tick writes invalidate reliably.
pub(super) fn cached_graph_arc(path: &PathBuf) -> Option<Arc<MemoryGraph>> {
    let stamp = graph_stamp(path);
    let cache = graph_cache().lock().ok()?;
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
        return WarmClaim::Claimed;
    };
    if let Some(entry) = cache.entries.get(path)
        && entry.stamp == stamp
    {
        return WarmClaim::AlreadyWarm(Arc::clone(&entry.graph));
    }
    if let Some(notify) = cache.in_flight_warm.get(path) {
        return WarmClaim::InFlight(Arc::clone(notify));
    }
    cache
        .in_flight_warm
        .insert(path.clone(), Arc::new(Notify::new()));
    WarmClaim::Claimed
}

/// Claim a deduplicated background warm-up slot for `path`. Returns `false` if
/// the cache already holds a fresh graph or another warm task is in flight.
pub(super) fn try_begin_warm(path: &PathBuf) -> bool {
    matches!(claim_warm_or_subscribe(path), WarmClaim::Claimed)
}

pub(super) fn finish_warm(path: &PathBuf) {
    let notify = graph_cache()
        .lock()
        .ok()
        .and_then(|mut cache| cache.in_flight_warm.remove(path));
    if let Some(notify) = notify {
        notify.notify_waiters();
    }
}
