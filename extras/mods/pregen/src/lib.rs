//! Built-in `/pregen` mod (`extras/mods/pregen/`): generates, lights, and saves every chunk of a
//! square or circle ahead of players using Sunrise's general mod API (`LevelRef::request_chunk`,
//! `LevelRef::drain_chunk_requests`, and `SavedChunkReader`).
//!
//! Modelled on NeoForge's `/neoforge generate` (`GenerateCommand.java:32`, `GenerationTask.java`):
//! - Permission level 4 (`LEVEL_OWNERS`).
//! - Bounded sliding window (`BATCH_SIZE = 32`, `QUEUE_THRESHOLD = 8`).
//! - Already-saved chunks are skipped via `SavedChunkReader::region_chunks`.
//! - No keep-awake hook: on a dedicated server, `/pregen` runs while the server is not paused;
//!   set vanilla's `pause-when-empty-seconds=0` for unattended runs.

use mod_api::{
    Answered, ChunkRequestRef, Command, CommandArgumentValue, CommandInvocation, CommandSource,
    DimensionKey, Hooks, HostSide, LevelRef, LevelTickPostEvent, LevelUnloadEvent,
    RegisterCommandsEvent, SavedChunkReader, ServerHost, ServerStoppingEvent, Text,
};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Embedded `sunrise-mod.toml` — the single source of truth for `id`, `version`, `side`, and
/// `default_enabled` passed to `sunrise_game::BuiltInMod`.
pub const MANIFEST_TOML: &str = include_str!("../sunrise-mod.toml");

/// Permission level required for `/pregen`, matching NeoForge's `/neoforge generate`
/// (`GenerateCommand.java:32`, `Commands.LEVEL_OWNERS`).
const PREGEN_PERMISSION: u8 = 4;

/// Maximum concurrent in-flight chunk requests, matching NeoForge `GenerationTask.java:37`.
const BATCH_SIZE: usize = 32;

/// Refill threshold for in-flight requests, matching NeoForge `GenerationTask.java:38`.
const QUEUE_THRESHOLD: usize = 8;

/// How often periodic progress is reported while a task runs.
const REPORT_EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Square,
    Circle,
}

/// Deterministic chunk-by-chunk planner over a square or circle of chunk radius `radius` around
/// `center`, holding O(1) memory even for world-border-sized radii.
#[derive(Clone, Debug)]
struct AreaCursor {
    center: [i32; 2],
    radius: i32,
    shape: Shape,
    row_z: i32,
    col_x: i32,
    row_end_x: i32,
    done_iterating: bool,
    total: u64,
}

impl AreaCursor {
    fn new(center: [i32; 2], radius: i32, shape: Shape) -> Self {
        let radius = radius.max(0);
        let mut total = 0u64;
        for dz in -radius..=radius {
            if let Some(h) = half_width(radius, shape, dz) {
                total += (i64::from(h) * 2 + 1) as u64;
            }
        }
        let mut cursor = Self {
            center,
            radius,
            shape,
            row_z: center[1] - radius,
            col_x: 0,
            row_end_x: -1,
            done_iterating: false,
            total,
        };
        cursor.init_row();
        cursor
    }

    fn init_row(&mut self) {
        while self.row_z <= self.center[1] + self.radius {
            if let Some(h) = half_width(self.radius, self.shape, self.row_z - self.center[1]) {
                self.col_x = self.center[0] - h;
                self.row_end_x = self.center[0] + h;
                return;
            }
            self.row_z += 1;
        }
        self.done_iterating = true;
    }

    fn next_chunk(&mut self) -> Option<[i32; 2]> {
        if self.done_iterating {
            return None;
        }
        let pos = [self.col_x, self.row_z];
        if self.col_x < self.row_end_x {
            self.col_x += 1;
        } else {
            self.row_z += 1;
            self.init_row();
        }
        Some(pos)
    }
}

fn half_width(radius: i32, shape: Shape, dz: i32) -> Option<i32> {
    let (r, d) = (i64::from(radius), i64::from(dz));
    match shape {
        Shape::Square => (d.abs() <= r).then_some(radius),
        Shape::Circle => (d * d <= r * r).then(|| (r * r - d * d).isqrt() as i32),
    }
}

struct PregenTask {
    dimension: DimensionKey,
    dimension_id: String,
    cursor: AreaCursor,
    paused: bool,
    ok: u64,
    skipped: u64,
    errors: u64,
    ran: Duration,
    resumed: Instant,
    reported: Instant,
    in_flight: HashMap<[i32; 2], ChunkRequestRef>,
    /// Cached region chunk sets `(rx, rz) -> saved chunk positions` from `SavedChunkReader`.
    saved_regions: HashMap<[i32; 2], HashSet<[i32; 2]>>,
}

impl PregenTask {
    fn new(
        dimension: DimensionKey,
        dimension_id: String,
        center: [i32; 2],
        radius: i32,
        shape: Shape,
    ) -> Self {
        let now = Instant::now();
        Self {
            dimension,
            dimension_id,
            cursor: AreaCursor::new(center, radius, shape),
            paused: false,
            ok: 0,
            skipped: 0,
            errors: 0,
            ran: Duration::ZERO,
            resumed: now,
            reported: now,
            in_flight: HashMap::new(),
            saved_regions: HashMap::new(),
        }
    }

    fn completed(&self) -> u64 {
        self.ok + self.skipped + self.errors
    }

    fn running_for(&self) -> Duration {
        if self.paused {
            self.ran
        } else {
            self.ran + self.resumed.elapsed()
        }
    }

    fn is_finished(&self) -> bool {
        self.cursor.done_iterating && self.in_flight.is_empty()
    }

    fn is_saved(&mut self, reader: &SavedChunkReader, pos: [i32; 2]) -> bool {
        let region = [pos[0] >> 5, pos[1] >> 5];
        let set = self.saved_regions.entry(region).or_insert_with(|| {
            reader
                .region_chunks(region[0], region[1])
                .map(|v| v.into_iter().collect())
                .unwrap_or_default()
        });
        set.contains(&pos)
    }

    fn progress_line(&self) -> String {
        let done = self.completed();
        let total = self.cursor.total;
        let seconds = self.running_for().as_secs_f64();
        let rate = done as f64 / seconds.max(1e-3);
        let left = total.saturating_sub(done);
        let eta = if done >= total {
            "nothing".to_owned()
        } else if rate > 0.0 {
            format_duration(left as f64 / rate)
        } else {
            "unknown".to_owned()
        };
        let pct = 100.0 * done as f64 / total.max(1) as f64;
        if self.errors > 0 {
            format!(
                "Pregenerating {}: {done} of {total} chunks ({pct:.1}%, {} skipped, {} errors), {rate:.1} chunks/s, {eta} left",
                self.dimension_id, self.skipped, self.errors
            )
        } else {
            format!(
                "Pregenerating {}: {done} of {total} chunks ({pct:.1}%, {} skipped), {rate:.1} chunks/s, {eta} left",
                self.dimension_id, self.skipped
            )
        }
    }

    fn cancel_in_flight(&mut self, host: &mut dyn ServerHost) {
        for (_, req) in self.in_flight.drain() {
            req.cancel(host);
        }
    }

    fn refill(&mut self, host: &mut dyn ServerHost, level: LevelRef) {
        if self.paused || self.in_flight.len() > QUEUE_THRESHOLD {
            return;
        }
        let saved_reader = level.saved_chunk_reader(host);
        while self.in_flight.len() < BATCH_SIZE {
            let Some(pos) = self.cursor.next_chunk() else {
                break;
            };
            if let Some(ref reader) = saved_reader
                && self.is_saved(reader, pos)
            {
                self.skipped += 1;
                continue;
            }
            match level.request_chunk(host, pos) {
                Ok(req) => {
                    self.in_flight.insert(pos, req);
                }
                Err(_) => {
                    self.errors += 1;
                }
            }
        }
    }
}

static ACTIVE: LazyLock<Mutex<Option<PregenTask>>> = LazyLock::new(|| Mutex::new(None));

fn format_duration(seconds: f64) -> String {
    let s = seconds.round() as u64;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, s) => format!("{h}h {m:02}m {s:02}s"),
    }
}

fn cmd_start(
    host: &mut dyn ServerHost,
    _source: &CommandSource,
    inv: &CommandInvocation,
) -> Result<i32, Box<Text>> {
    let mut guard = ACTIVE.lock().unwrap();
    if guard.is_some() {
        return Err(Box::new(Text::literal(
            "Pregeneration is already running: /pregen cancel stops it",
        )));
    }
    let radius_blocks = match inv.argument("radius") {
        Some(CommandArgumentValue::Integer(r)) => *r,
        _ => 0,
    };
    let shape = if inv.literals.iter().any(|l| l == "circle") {
        Shape::Circle
    } else {
        Shape::Square
    };
    let [bx, bz] = match inv.argument("center") {
        Some(CommandArgumentValue::ColumnPos(pos)) => *pos,
        _ => [
            inv.position[0].floor() as i32,
            inv.position[2].floor() as i32,
        ],
    };
    let dim_id = mod_api::dimension_id(inv.dimension)
        .unwrap_or("minecraft:overworld")
        .to_owned();
    let task = PregenTask::new(
        inv.dimension,
        dim_id.clone(),
        [bx >> 4, bz >> 4],
        radius_blocks >> 4,
        shape,
    );
    let total = task.cursor.total;
    let shape_name = match shape {
        Shape::Square => "square",
        Shape::Circle => "circle",
    };
    let msg = format!(
        "Pregenerating {total} chunks of {dim_id}: a {shape_name} of radius {radius_blocks} around {bx} {bz}"
    );
    *guard = Some(task);
    drop(guard);
    let _ = host.commands().feedback(Text::literal(msg), true);
    Ok(total.min(i32::MAX as u64) as i32)
}

fn cmd_pause_or_continue(host: &mut dyn ServerHost, pause: bool) -> Result<i32, Box<Text>> {
    let mut guard = ACTIVE.lock().unwrap();
    let Some(task) = guard.as_mut() else {
        return Err(Box::new(Text::literal("No pregeneration is running")));
    };
    if task.paused != pause {
        task.paused = pause;
        if pause {
            task.ran += task.resumed.elapsed();
            task.cancel_in_flight(host);
        } else {
            task.resumed = Instant::now();
        }
    }
    let prefix = if pause { "Paused. " } else { "Continuing. " };
    let line = format!("{prefix}{}", task.progress_line());
    drop(guard);
    let _ = host.commands().feedback(Text::literal(line), true);
    Ok(1)
}

fn cmd_cancel(
    host: &mut dyn ServerHost,
    _source: &CommandSource,
    _inv: &CommandInvocation,
) -> Result<i32, Box<Text>> {
    let mut guard = ACTIVE.lock().unwrap();
    let Some(mut task) = guard.take() else {
        return Err(Box::new(Text::literal("No pregeneration is running")));
    };
    task.cancel_in_flight(host);
    let done = task.completed();
    let line = format!("Cancelled. {}", task.progress_line());
    drop(guard);
    let _ = host.commands().feedback(Text::literal(line), true);
    Ok(done.min(i32::MAX as u64) as i32)
}

fn cmd_status(
    host: &mut dyn ServerHost,
    _source: &CommandSource,
    _inv: &CommandInvocation,
) -> Result<i32, Box<Text>> {
    let guard = ACTIVE.lock().unwrap();
    let Some(task) = guard.as_ref() else {
        return Err(Box::new(Text::literal("No pregeneration is running")));
    };
    let done = task.completed();
    let line = task.progress_line();
    drop(guard);
    let _ = host.commands().feedback(Text::literal(line), false);
    Ok(done.min(i32::MAX as u64) as i32)
}

fn cmd_help(
    host: &mut dyn ServerHost,
    _source: &CommandSource,
    _inv: &CommandInvocation,
) -> Result<i32, Box<Text>> {
    let help = concat!(
        "/pregen start <radius> [square|circle] [<x> <z>] | status | pause | continue | cancel. ",
        "On a dedicated server, pregeneration runs only while the server is not paused; ",
        "set pause-when-empty-seconds=0 in server.properties for unattended runs."
    );
    let _ = host.commands().feedback(Text::literal(help), false);
    Ok(1)
}

#[derive(Default)]
struct PregenMod;

#[mod_api::sunrise_mod]
impl Hooks for PregenMod {
    fn register_commands(&self, event: &mut RegisterCommandsEvent<'_>) {
        event.commands.push(Answered::new(
            Command::op(
                "pregen start <radius:integer(0,30000000)>",
                PREGEN_PERMISSION,
            )
            .executes(cmd_start),
        ));
        event.commands.push(Answered::new(
            Command::op(
                "pregen start <radius:integer(0,30000000)> square [center:column_pos]",
                PREGEN_PERMISSION,
            )
            .executes(cmd_start),
        ));
        event.commands.push(Answered::new(
            Command::op(
                "pregen start <radius:integer(0,30000000)> circle [center:column_pos]",
                PREGEN_PERMISSION,
            )
            .executes(cmd_start),
        ));
        event.commands.push(Answered::new(
            Command::op("pregen status", PREGEN_PERMISSION).executes(cmd_status),
        ));
        event.commands.push(Answered::new(
            Command::op("pregen pause", PREGEN_PERMISSION)
                .executes(|h, _, _| cmd_pause_or_continue(h, true)),
        ));
        event.commands.push(Answered::new(
            Command::op("pregen continue", PREGEN_PERMISSION)
                .executes(|h, _, _| cmd_pause_or_continue(h, false)),
        ));
        event.commands.push(Answered::new(
            Command::op("pregen cancel", PREGEN_PERMISSION).executes(cmd_cancel),
        ));
        event.commands.push(Answered::new(
            Command::op("pregen help", PREGEN_PERMISSION).executes(cmd_help),
        ));
    }

    fn level_tick_post(&self, host: HostSide<'_>, event: &mut LevelTickPostEvent) {
        let HostSide::Server(host) = host else {
            return;
        };
        let level = event.level;
        let dim = level.dimension();
        let mut announce: Option<String> = None;

        {
            let mut guard = ACTIVE.lock().unwrap();
            let Some(task) = guard.as_mut() else {
                return;
            };
            if task.dimension != dim || task.paused {
                return;
            }
            if let Ok(completed) = level.drain_chunk_requests(host) {
                for item in completed {
                    if task.in_flight.remove(&item.pos).is_some() {
                        match item.result {
                            Ok(_) => task.ok += 1,
                            Err(_) => task.errors += 1,
                        }
                    }
                }
            }
            task.refill(host, level);
            let finished = task.is_finished();
            if finished || task.reported.elapsed() >= REPORT_EVERY {
                task.reported = Instant::now();
                let line = if finished {
                    format!("Done. {}", task.progress_line())
                } else {
                    task.progress_line()
                };
                announce = Some(line);
                if finished {
                    *guard = None;
                }
            }
        }

        if let Some(line) = announce {
            log::info!("{line}");
            let _ = host.messages().broadcast(Text::literal(line));
        }
    }

    fn level_unload(&self, host: &mut dyn ServerHost, event: &mut LevelUnloadEvent) {
        let mut guard = ACTIVE.lock().unwrap();
        if guard
            .as_ref()
            .is_some_and(|t| t.dimension == event.level.dimension())
            && let Some(mut task) = guard.take()
        {
            task.cancel_in_flight(host);
        }
    }

    fn server_stopping(&self, host: &mut dyn ServerHost, _event: &mut ServerStoppingEvent) {
        let mut guard = ACTIVE.lock().unwrap();
        if let Some(mut task) = guard.take() {
            task.cancel_in_flight(host);
        }
    }
}

/// Entry point passed to `sunrise_game::BuiltInMod { hooks: sunrise_pregen::mod_hooks, .. }`.
pub fn mod_hooks() -> Box<dyn mod_api::Hooks> {
    hooks()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_cursor_visits_every_chunk_once_for_square_and_circle() {
        for shape in [Shape::Square, Shape::Circle] {
            for (center, radius) in [([0, 0], 0), ([3, -7], 5), ([-12, 8], 19)] {
                let mut cursor = AreaCursor::new(center, radius, shape);
                let r = i64::from(radius);
                let expected: HashSet<[i32; 2]> = (-radius..=radius)
                    .flat_map(|dz| (-radius..=radius).map(move |dx| [dx, dz]))
                    .filter(|&[dx, dz]| {
                        shape == Shape::Square
                            || i64::from(dx).pow(2) + i64::from(dz).pow(2) <= r * r
                    })
                    .map(|[dx, dz]| [center[0] + dx, center[1] + dz])
                    .collect();
                assert_eq!(cursor.total, expected.len() as u64);
                let mut seen = HashSet::new();
                while let Some(pos) = cursor.next_chunk() {
                    assert!(seen.insert(pos), "duplicate chunk {pos:?}");
                }
                assert_eq!(seen, expected);
            }
        }
    }

    #[test]
    fn huge_world_border_radius_plans_instantly() {
        let started = Instant::now();
        let cursor = AreaCursor::new([0, 0], 30_000_000 >> 4, Shape::Circle);
        assert!(cursor.total > 11_000_000_000_000);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn format_duration_covers_seconds_minutes_and_hours() {
        assert_eq!(format_duration(42.0), "42s");
        assert_eq!(format_duration(125.0), "2m 05s");
        assert_eq!(format_duration(3723.0), "1h 02m 03s");
    }
}
