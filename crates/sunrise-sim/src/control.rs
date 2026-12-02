//! Frame statistics for the benchmark and the control commands that report them. The control
//! endpoint itself (`Server`, `connect`, `Stream`) is `sunrise_control`, re-exported here for
//! the engine's own users.
pub use sunrise_control::*;

use crate::perf_types::RenderCacheStats;
use std::time::Instant;
use sunrise_threads::alloc_count::{Counts, ON};

/// Frame durations since the last reset, summarized like the Java recorder,
/// with the CPU part of each frame and GPU times from timestamp queries.
#[derive(Default)]
pub struct FrameStats {
    millis: Vec<f32>,
    cpu: Vec<f32>,
    gpu: Vec<f32>,
    /// Milliseconds per frame phase (`PHASES`), one entry per rendered frame.
    phases: Vec<[f32; PHASES.len()]>,
    /// Per rendered frame during a raw flight: unload entries visited, upload
    /// elements sorted and upload elements merged.
    streaming_work: Vec<[u64; 3]>,
    /// Meshes submitted to the renderer and their bytes as the upload budget counts them
    /// (`Renderer::mesh_upload_bytes`): the vertices at 24 bytes each, compact records too
    /// (which copy about a quarter of that), and a `shaders/` pack's stream and sources beside
    /// them as copied.
    streaming_uploads: Vec<[u64; 2]>,
    /// Column-load writes and item-render entity visits, per rendered frame.
    streaming_block_entities: Vec<[u64; 2]>,
    /// The same frames' wall milliseconds, by streaming span. None when it did not run.
    streaming_spans: Vec<[Option<f32>; STREAMING_SPANS.len()]>,
    static_snapshot_rebuilds: u64,
    static_snapshot_bytes_built: u64,
    static_bytes_uploaded: u64,
    static_entities_drawn: u64,
    dynamic_entities_drawn: u64,
    /// Window-thread allocations and bytes of each rendered frame (`alloc-count` builds).
    allocs: Vec<u32>,
    alloc_bytes: Vec<u64>,
    /// Window-thread frees summed over the frames in `allocs`.
    alloc_frees: u64,
    /// When the first and the last frame since the reset were recorded.
    alloc_span: Option<(Instant, Instant)>,
    /// All threads' counts over the frames after the first, the time base of the rates.
    alloc_process: Counts,
}

/// The parts of a frame's CPU time: world streaming and uploads, game ticks,
/// building the frame's geometry and HUD, and the renderer's own work.
pub const PHASES: [&str; 4] = ["update", "tick", "prepare", "render"];

const STREAMING_SPANS: [&str; 6] = [
    "unload_block_entities",
    "order_uploads",
    "upload",
    "upload_queue",
    "load_block_entities",
    "block_entity_items",
];

fn percentiles(values: &[f32]) -> serde_json::Value {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len();
    if n == 0 {
        return serde_json::Value::Null;
    }
    let total: f64 = sorted.iter().map(|&m| f64::from(m)).sum();
    let percentile = |p: f64| sorted[((n as f64 * p).ceil() as usize).clamp(1, n) - 1];
    serde_json::json!({
        "avg_ms": total / n as f64,
        "p50_ms": percentile(0.5),
        "p95_ms": percentile(0.95),
        "p99_ms": percentile(0.99),
        "max_ms": sorted[n - 1],
    })
}

impl FrameStats {
    const LIMIT: usize = 1 << 20;
    pub fn record(&mut self, millis: f32) {
        if self.millis.len() < Self::LIMIT {
            self.millis.push(millis);
        }
    }
    /// The frame's own work: its duration minus waits for the GPU, the
    /// display and the frame limiter.
    pub fn record_cpu(&mut self, millis: f32) {
        if self.cpu.len() < Self::LIMIT {
            self.cpu.push(millis);
        }
    }
    pub fn record_phases(&mut self, millis: [f32; PHASES.len()]) {
        if self.phases.len() < Self::LIMIT {
            self.phases.push(millis);
        }
    }
    /// Average milliseconds per phase over the frames whose CPU time is at
    /// least `min_cpu` (all frames for 0): where the slow frames go.
    fn phase_average(&self, min_cpu: f32) -> serde_json::Value {
        let mut sums = [0.0f64; PHASES.len()];
        let mut n = 0;
        for (i, phases) in self.phases.iter().enumerate() {
            if self.cpu.get(i).is_some_and(|&c| c >= min_cpu) {
                for (sum, m) in sums.iter_mut().zip(phases) {
                    *sum += f64::from(*m);
                }
                n += 1;
            }
        }
        PHASES
            .iter()
            .zip(sums)
            .map(|(name, sum)| (name.to_string(), (sum / f64::from(n.max(1))).into()))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
    pub fn record_gpu(&mut self, millis: &[f32]) {
        if self.gpu.len() < Self::LIMIT {
            self.gpu.extend_from_slice(millis);
        }
    }
    /// Block-entity cache counters for the frame just rendered.
    pub fn record_block_entities(&mut self, stats: RenderCacheStats) {
        self.static_snapshot_rebuilds += stats.snapshot_rebuilds;
        self.static_snapshot_bytes_built += stats.snapshot_bytes_built;
        self.static_bytes_uploaded += stats.static_bytes_uploaded;
        self.static_entities_drawn += stats.static_entities_drawn;
        self.dynamic_entities_drawn += stats.dynamic_entities_drawn;
    }
    /// Streaming work and wall times for one rendered frame of a raw flight.
    pub fn record_streaming_work(
        &mut self,
        visited: u64,
        sorted: usize,
        merged: usize,
        mesh_uploads: [u64; 2],
        block_entity_work: [u64; 2],
        spans: &[crate::spans::Span],
    ) {
        if self.streaming_work.len() < Self::LIMIT {
            self.streaming_work
                .push([visited, sorted as u64, merged as u64]);
            self.streaming_uploads.push(mesh_uploads);
            self.streaming_block_entities.push(block_entity_work);
            let mut times = [None; STREAMING_SPANS.len()];
            for span in spans {
                if let Some(index) = STREAMING_SPANS.iter().position(|&name| name == span.name) {
                    *times[index].get_or_insert(0.0) += span.ms;
                }
            }
            self.streaming_spans.push(times);
        }
    }

    /// Adds every frame's time (`frame_ms`, `cpu_ms`, `gpu_ms`) to a summary.
    pub fn add_series(&self, summary: &mut serde_json::Value) {
        summary["frame_ms"] = self.millis.clone().into();
        summary["cpu_ms"] = self.cpu.clone().into();
        summary["gpu_ms"] = self.gpu.clone().into();
    }

    /// Adds streaming measurements only to a raw flight reply.
    pub fn add_flight_series(&self, summary: &mut serde_json::Value) {
        if !self.streaming_work.is_empty() {
            summary["streaming_work"] = serde_json::json!(self.streaming_work);
            summary["streaming_uploads"] = serde_json::json!(self.streaming_uploads);
            summary["streaming_block_entities"] = serde_json::json!(self.streaming_block_entities);
            summary["streaming_span_ms"] = STREAMING_SPANS
                .iter()
                .enumerate()
                .map(|(index, &name)| {
                    let times: Vec<_> = self.streaming_spans.iter().map(|t| t[index]).collect();
                    (name.to_owned(), serde_json::json!(times))
                })
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
    }
    /// One frame's allocations: this thread's since the last frame, all threads' since then.
    pub fn record_allocs(&mut self, window: Counts, process: Counts, now: Instant) {
        if self.allocs.len() < Self::LIMIT {
            self.allocs
                .push(u32::try_from(window.allocs).unwrap_or(u32::MAX));
            self.alloc_bytes.push(window.bytes);
            self.alloc_frees += window.frees;
        }
        match &mut self.alloc_span {
            None => self.alloc_span = Some((now, now)),
            Some((_, last)) => {
                *last = now;
                let sum = &mut self.alloc_process;
                sum.allocs += process.allocs;
                sum.bytes += process.bytes;
                sum.frees += process.frees;
                sum.freed += process.freed;
            }
        }
    }
    /// Window-thread allocations of every recorded frame, in order.
    pub fn alloc_counts(&self) -> &[u32] {
        &self.allocs
    }
    /// Window-thread bytes allocated in every recorded frame, in order.
    pub fn alloc_bytes(&self) -> &[u64] {
        &self.alloc_bytes
    }
    /// The `alloc` object of [`summary`](Self::summary), `null` before a frame was recorded.
    fn alloc_summary(&self) -> serde_json::Value {
        let n = self.allocs.len();
        if n == 0 {
            return serde_json::Value::Null;
        }
        let round = |v: f64| (v * 10.0).round() / 10.0;
        let stats = |mut values: Vec<f64>| {
            values.sort_by(f64::total_cmp);
            let pick = |p: f64| values[((n as f64 * p).ceil() as usize).clamp(1, n) - 1];
            serde_json::json!({
                "avg": round(values.iter().sum::<f64>() / n as f64),
                "p50": round(pick(0.5)),
                "p95": round(pick(0.95)),
                "max": round(values[n - 1]),
            })
        };
        let per_second =
            |amount: u64, seconds: f64| (seconds > 0.0).then(|| round(amount as f64 / seconds));
        let seconds = self.alloc_span.map_or(0.0, |(first, last)| {
            last.duration_since(first).as_secs_f64()
        });
        let mib = |bytes: u64| bytes as f64 / 1048576.0;
        let process = &self.alloc_process;
        serde_json::json!({
            "window_thread": {
                "allocs_per_frame": stats(self.allocs.iter().map(|&a| f64::from(a)).collect()),
                "kib_per_frame": stats(self.alloc_bytes.iter().map(|&b| b as f64 / 1024.0).collect()),
                "frees_per_frame_avg": round(self.alloc_frees as f64 / n as f64),
            },
            "process": {
                "allocs_per_s": per_second(process.allocs, seconds),
                "mib_per_s": (seconds > 0.0).then(|| round(mib(process.bytes) / seconds)),
                "frees_per_s": per_second(process.frees, seconds),
                "net_mib": round(mib(process.bytes) - mib(process.freed)),
            },
        })
    }
    pub fn reset(&mut self) {
        self.millis.clear();
        self.cpu.clear();
        self.gpu.clear();
        self.phases.clear();
        self.streaming_work.clear();
        self.streaming_uploads.clear();
        self.streaming_block_entities.clear();
        self.streaming_spans.clear();
        self.static_snapshot_rebuilds = 0;
        self.static_snapshot_bytes_built = 0;
        self.static_bytes_uploaded = 0;
        self.static_entities_drawn = 0;
        self.dynamic_entities_drawn = 0;
        self.allocs.clear();
        self.alloc_bytes.clear();
        self.alloc_frees = 0;
        self.alloc_span = None;
        self.alloc_process = Counts::default();
    }
    pub fn summary(&self) -> serde_json::Value {
        let mut sorted = self.millis.clone();
        sorted.sort_by(f32::total_cmp);
        let n = sorted.len();
        if n == 0 {
            return serde_json::json!({ "frames": 0 });
        }
        let total: f64 = sorted.iter().map(|&m| f64::from(m)).sum();
        let percentile = |p: f64| sorted[((n as f64 * p).ceil() as usize).clamp(1, n) - 1];
        // Average frame time of the slowest 1% (0.1%) of frames, as frames per second.
        let low = |per: usize| {
            let slowest = n.div_ceil(per);
            let slow: f64 = sorted[n - slowest..]
                .iter()
                .map(|&m| f64::from(m))
                .sum::<f64>()
                / slowest as f64;
            1000.0 / slow
        };
        // Where the slowest 1% of frames by CPU time go.
        let slow_phases = {
            let mut cpu = self.cpu.clone();
            cpu.sort_by(f32::total_cmp);
            let p99 = cpu
                .get(cpu.len().saturating_sub(cpu.len().div_ceil(100)))
                .copied();
            p99.map_or(serde_json::Value::Null, |p| self.phase_average(p))
        };
        serde_json::json!({
            "frames": n,
            "seconds": total / 1000.0,
            "avg_fps": n as f64 * 1000.0 / total,
            "low_1pct_fps": low(100),
            "low_01pct_fps": low(1000),
            "p50_ms": percentile(0.5),
            "p95_ms": percentile(0.95),
            "p99_ms": percentile(0.99),
            "max_ms": sorted[n - 1],
            "cpu": percentiles(&self.cpu),
            "gpu": percentiles(&self.gpu),
            "phases_avg_ms": self.phase_average(0.0),
            "slow_phases_avg_ms": slow_phases,
            "static_snapshot_rebuilds": self.static_snapshot_rebuilds,
            "static_snapshot_bytes_built": self.static_snapshot_bytes_built,
            "static_bytes_uploaded": self.static_bytes_uploaded,
            "static_entities_drawn": self.static_entities_drawn,
            "dynamic_entities_drawn": self.dynamic_entities_drawn,
            "static_entities_drawn_avg_per_frame": self.static_entities_drawn as f64 / n as f64,
            "dynamic_entities_drawn_avg_per_frame": self.dynamic_entities_drawn as f64 / n as f64,
            "alloc": if ON { self.alloc_summary() } else { serde_json::Value::Null },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_series_cover_every_frame_the_summary_counts() {
        let mut stats = FrameStats::default();
        let span = |name, ms, cpu_ms| crate::spans::Span {
            name,
            ms,
            cpu_ms: Some(cpu_ms),
            depth: 1,
        };
        let samples = [
            vec![
                span("unload_block_entities", 0.25, 0.125),
                span("unload_block_entities", 0.125, 0.0625),
                span("order_uploads", 0.5, 0.25),
                span("upload_queue", 1.0, 0.5),
                span("upload_queue", 0.125, 0.0625),
                span("load_block_entities", 0.25, 0.125),
                span("load_block_entities", 0.125, 0.0625),
                span("block_entity_items", 0.125, 0.0625),
                span("block_entity_items", 0.0625, 0.03125),
            ],
            vec![],
            vec![
                span("upload", 0.25, 0.125),
                span("block_entity_items", 0.25, 0.125),
            ],
        ];
        let uploads = [[7, 8192], [0, 0], [2, 1024]];
        let block_entity_work = [[3, 256], [0, 0], [0, 324]];
        for (((ms, spans), uploads), work) in [4.0, 5.0, 6.0]
            .into_iter()
            .zip(samples)
            .zip(uploads)
            .zip(block_entity_work)
        {
            stats.record(ms);
            stats.record_cpu(ms / 2.0);
            stats.record_streaming_work(5, 13, 23, uploads, work, &spans);
        }
        let mut summary = stats.summary();
        assert!(summary.get("frame_ms").is_none());
        stats.add_series(&mut summary);
        assert_eq!(summary["frame_ms"], serde_json::json!([4.0, 5.0, 6.0]));
        assert_eq!(summary["cpu_ms"], serde_json::json!([2.0, 2.5, 3.0]));
        assert_eq!(summary["gpu_ms"], serde_json::json!([]));
        assert_eq!(summary["frames"], 3);
        assert!(summary.get("streaming_work").is_none());
        assert!(summary.get("streaming_uploads").is_none());
        assert!(summary.get("streaming_block_entities").is_none());
        assert!(summary.get("streaming_span_ms").is_none());

        stats.add_flight_series(&mut summary);
        assert_eq!(
            summary["streaming_work"],
            serde_json::json!([[5, 13, 23], [5, 13, 23], [5, 13, 23]])
        );
        assert_eq!(
            summary["streaming_uploads"],
            serde_json::json!([[7, 8192], [0, 0], [2, 1024]])
        );
        assert_eq!(
            summary["streaming_block_entities"],
            serde_json::json!([[3, 256], [0, 0], [0, 324]])
        );
        assert_eq!(
            summary["streaming_span_ms"],
            serde_json::json!({
                "unload_block_entities": [0.375, null, null],
                "order_uploads": [0.5, null, null],
                "upload": [null, null, 0.25],
                "upload_queue": [1.125, null, null],
                "load_block_entities": [0.375, null, null],
                "block_entity_items": [0.1875, null, 0.25],
            })
        );

        stats.reset();
        let mut summary = stats.summary();
        stats.add_flight_series(&mut summary);
        assert!(summary.get("streaming_work").is_none());
        assert!(summary.get("streaming_uploads").is_none());
        assert!(summary.get("streaming_block_entities").is_none());
        assert!(summary.get("streaming_span_ms").is_none());
    }

    #[test]
    fn frame_summary_reports_block_entity_cache_work() {
        let mut stats = FrameStats::default();
        stats.record(10.0);
        stats.record_cpu(5.0);
        stats.record_block_entities(RenderCacheStats {
            snapshot_rebuilds: 2,
            snapshot_bytes_built: 128,
            static_bytes_uploaded: 96,
            static_entities_drawn: 4,
            dynamic_entities_drawn: 3,
        });

        let summary = stats.summary();
        assert_eq!(summary["static_snapshot_rebuilds"], 2);
        assert_eq!(summary["static_snapshot_bytes_built"], 128);
        assert_eq!(summary["static_bytes_uploaded"], 96);
        assert_eq!(summary["static_entities_drawn"], 4);
        assert_eq!(summary["dynamic_entities_drawn"], 3);
        assert_eq!(summary["static_entities_drawn_avg_per_frame"], 4.0);
        assert_eq!(summary["dynamic_entities_drawn_avg_per_frame"], 3.0);
    }

    fn counts(allocs: u64, bytes: u64, frees: u64, freed: u64) -> Counts {
        Counts {
            allocs,
            bytes,
            frees,
            freed,
        }
    }

    #[test]
    fn allocations_are_summarized_per_frame_and_per_second() {
        let mut stats = FrameStats::default();
        let start = Instant::now();
        for (i, a) in [100u64, 200, 300, 400, 1000].into_iter().enumerate() {
            // Window: 10 blocks kept; process: twice the blocks, 1 MiB per 100, 20 blocks and 1 MiB kept.
            let window = counts(a, a * 1024, a - 10, 0);
            let all = counts(
                2 * a,
                (2 * a / 100) << 20,
                2 * a - 20,
                ((2 * a / 100) - 1) << 20,
            );
            stats.record_allocs(window, all, start + Duration::from_millis(100 * i as u64));
        }
        let alloc = stats.alloc_summary();
        let window = &alloc["window_thread"];
        assert_eq!(window["allocs_per_frame"]["avg"], 400.0);
        assert_eq!(window["allocs_per_frame"]["p50"], 300.0);
        assert_eq!(window["allocs_per_frame"]["p95"], 1000.0);
        assert_eq!(window["allocs_per_frame"]["max"], 1000.0);
        assert_eq!(window["kib_per_frame"]["p50"], 300.0);
        assert_eq!(window["frees_per_frame_avg"], 390.0);
        // The first frame only starts the clock: the rates cover the four after it, 0.4 s.
        let process = &alloc["process"];
        assert_eq!(process["allocs_per_s"], 9500.0);
        assert_eq!(process["frees_per_s"], 9300.0);
        assert_eq!(process["mib_per_s"], 95.0);
        assert_eq!(process["net_mib"], 4.0);
        assert_eq!(stats.alloc_counts(), [100, 200, 300, 400, 1000]);
    }

    #[test]
    fn one_frame_has_counts_but_no_rate() {
        let mut stats = FrameStats::default();
        stats.record_allocs(counts(5, 64, 5, 64), counts(9, 99, 9, 99), Instant::now());
        let alloc = stats.alloc_summary();
        assert_eq!(alloc["window_thread"]["allocs_per_frame"]["max"], 5.0);
        assert!(alloc["process"]["allocs_per_s"].is_null());
        assert!(FrameStats::default().alloc_summary().is_null());
    }

    #[test]
    fn the_summary_has_alloc_only_when_the_game_counts() {
        let mut stats = FrameStats::default();
        stats.record(10.0);
        stats.record_allocs(counts(5, 64, 5, 64), Counts::default(), Instant::now());
        assert_eq!(stats.summary()["alloc"].is_null(), !ON);
        stats.reset();
        assert!(stats.alloc_counts().is_empty() && stats.alloc_summary().is_null());
    }
}
