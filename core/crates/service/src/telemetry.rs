//! 运行时关键性能指标与诊断计数器：
//! - 各卷阶段耗时（MFT 枚举 / 目录水合 / USN 追平）、目录块数、USN 批次延迟与积压；
//! - 搜索延迟 P50 / P95、总数、取消与错误计数；
//! - 授权视图快照缓存命中率与目录可见性枚举耗时 P50 / P95；
//! - 周期性原子落盘到 `telemetry.json`，供 `rs-service --diagnose` 跨进程读取。

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const WINDOW_CAP: usize = 256;

#[derive(Default)]
pub struct LatencyWindow {
    samples: VecDeque<u64>,
}

impl LatencyWindow {
    pub fn record(&mut self, value: u64) {
        if self.samples.len() >= WINDOW_CAP {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    pub fn percentile(&self, p: f64) -> u64 {
        if self.samples.is_empty() {
            return 0;
        }
        let mut sorted: Vec<u64> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let idx = (((sorted.len() - 1) as f64) * p.clamp(0.0, 1.0)).round() as usize;
        sorted[idx.min(sorted.len() - 1)]
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VolumeMetrics {
    pub mount: String,
    pub phase: String,
    pub resumed_from_db: bool,
    pub dir_count: usize,
    pub enumerate_ms: u64,
    pub hydrate_ms: u64,
    pub catchup_ms: u64,
    pub usn_backlog: i64,
    pub last_usn_batch_ms: u64,
    pub usn_batches_total: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub updated_unix_secs: u64,
    pub pid: u32,
    pub search_total: u64,
    pub search_errors: u64,
    pub search_cancelled: u64,
    pub search_p50_us: u64,
    pub search_p95_us: u64,
    pub view_cache_hits: u64,
    pub view_cache_misses: u64,
    pub view_cache_hit_rate: f64,
    pub visibility_enum_count: u64,
    pub visibility_p50_us: u64,
    pub visibility_p95_us: u64,
    pub volumes: Vec<VolumeMetrics>,
}

#[derive(Default)]
pub struct Telemetry {
    search_total: AtomicU64,
    search_errors: AtomicU64,
    search_cancelled: AtomicU64,
    view_cache_hits: AtomicU64,
    view_cache_misses: AtomicU64,
    visibility_enum_count: AtomicU64,
    search_latencies_us: Mutex<LatencyWindow>,
    visibility_latencies_us: Mutex<LatencyWindow>,
    volumes: Mutex<BTreeMap<String, VolumeMetrics>>,
}

static GLOBAL_TELEMETRY: OnceLock<Telemetry> = OnceLock::new();

pub fn global() -> &'static Telemetry {
    GLOBAL_TELEMETRY.get_or_init(Telemetry::default)
}

pub fn default_telemetry_path() -> PathBuf {
    #[cfg(windows)]
    {
        crate::scm::default_program_data_dir().join("telemetry.json")
    }
    #[cfg(not(windows))]
    {
        std::env::temp_dir().join("rs-index").join("telemetry.json")
    }
}

impl Telemetry {
    pub fn record_search(&self, elapsed: Duration, ok: bool, cancelled: bool) {
        self.search_total.fetch_add(1, Ordering::Relaxed);
        if cancelled {
            self.search_cancelled.fetch_add(1, Ordering::Relaxed);
        } else if !ok {
            self.search_errors.fetch_add(1, Ordering::Relaxed);
        }
        let us = elapsed.as_micros().min(u64::MAX as u128) as u64;
        if let Ok(mut w) = self.search_latencies_us.lock() {
            w.record(us);
        }
    }

    pub fn record_view_cache(&self, hit: bool) {
        if hit {
            self.view_cache_hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.view_cache_misses.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_visibility_enum(&self, elapsed: Duration) {
        self.visibility_enum_count.fetch_add(1, Ordering::Relaxed);
        let us = elapsed.as_micros().min(u64::MAX as u128) as u64;
        if let Ok(mut w) = self.visibility_latencies_us.lock() {
            w.record(us);
        }
    }

    pub fn update_volume(&self, mount: &str, update: impl FnOnce(&mut VolumeMetrics)) {
        if let Ok(mut map) = self.volumes.lock() {
            let entry = map
                .entry(mount.to_owned())
                .or_insert_with(|| VolumeMetrics {
                    mount: mount.to_owned(),
                    ..Default::default()
                });
            update(entry);
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let hits = self.view_cache_hits.load(Ordering::Relaxed);
        let misses = self.view_cache_misses.load(Ordering::Relaxed);
        let total_cache = hits + misses;
        let hit_rate = if total_cache == 0 {
            0.0
        } else {
            hits as f64 / total_cache as f64
        };
        let (search_p50_us, search_p95_us) = self
            .search_latencies_us
            .lock()
            .map(|w| (w.percentile(0.50), w.percentile(0.95)))
            .unwrap_or((0, 0));
        let (visibility_p50_us, visibility_p95_us) = self
            .visibility_latencies_us
            .lock()
            .map(|w| (w.percentile(0.50), w.percentile(0.95)))
            .unwrap_or((0, 0));
        let volumes = self
            .volumes
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        let updated_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        TelemetrySnapshot {
            updated_unix_secs,
            pid: std::process::id(),
            search_total: self.search_total.load(Ordering::Relaxed),
            search_errors: self.search_errors.load(Ordering::Relaxed),
            search_cancelled: self.search_cancelled.load(Ordering::Relaxed),
            search_p50_us,
            search_p95_us,
            view_cache_hits: hits,
            view_cache_misses: misses,
            view_cache_hit_rate: hit_rate,
            visibility_enum_count: self.visibility_enum_count.load(Ordering::Relaxed),
            visibility_p50_us,
            visibility_p95_us,
            volumes,
        }
    }

    pub fn save_to_file(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(&self.snapshot())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        crate::persist::atomic_replace(&tmp, path)
    }

    pub fn load_from_file(path: &Path) -> io::Result<TelemetrySnapshot> {
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}
