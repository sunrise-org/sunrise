//! The engine's typed Driver (sunrise#7300, rulings R2 and R3): the steps a measuring tool asks
//! the game for, and the reports the game answers with.
//!
//! The engine diagnostics (`status` with its census fields, `memory`, `stats`, `bench`, `fly`,
//! `profile`, `trace`, the renderer switches, `screenshot-sequence`, `render-capture`,
//! `server-hold`, `stall`, `sculk`, `dragon-hurt`, `trade`, `mount-menu`) and Play with Friends'
//! `friends host|stop|status` are not agent tools: they are [`Step`]s, run on the game thread by
//! the client's `Driver` over the same engine functions those commands call, and answered with a
//! [`Report`] that serializes to the JSON the command replied with, so a harness reads the same
//! fields. A few world steps (open a world, teleport, look, set the time, run a command, press a
//! key) come with them, for what a measurement does before it measures.
//!
//! Two callers drive it: `--benchmark` ([`crate::benchmark`]) from a thread of the game, and the
//! `sunrise-dev` binary, which reads steps as JSON lines on its standard input. Neither is a
//! socket: the steps travel on a [`channel`] inside the process, and a game nobody drives has no
//! queue to look at.

use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::perf_types::{
    GpuSwitch, Parsed as ProfileRequest, ProfileSide, Request as ProfileAction, StartOptions,
    Threads,
};

/// One request to the game's Driver. As JSON, the variant is the `step` field in kebab case and
/// the fields beside it are its arguments: `{"step": "bench", "seconds": 4, "raw": true}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Step {
    /// The game's state with the census of every subsystem (renderer, streaming, audio, objects,
    /// projectiles, fishing, the dragon fight, block entities, Parallel Tick, lightning, maps, name
    /// tags, a remote server's stream).
    Status,
    /// The process's memory: heap, GPU and caches.
    Memory,
    /// The frame-time summary since the last reset (`raw`: every frame's times too), then a reset
    /// if asked.
    Stats {
        #[serde(default)]
        reset: bool,
        #[serde(default)]
        raw: bool,
    },
    /// Resets the frame statistics, waits `seconds` (0 to 86400) and answers with the summary.
    Bench {
        seconds: f64,
        #[serde(default)]
        raw: bool,
    },
    /// Flies the camera from `from` to `to` at constant speed in `seconds` (at least 0.1), facing
    /// along the line at `pitch`, and answers with the flight's frame summary.
    Fly {
        from: [f64; 3],
        to: [f64; 3],
        seconds: f64,
        #[serde(default = "default_pitch")]
        pitch: f32,
        #[serde(default)]
        raw: bool,
    },
    /// A performance capture of the window and, in single player, its server thread.
    Profile(ProfileRequest),
    /// A timeline-only capture written to a file.
    Trace { request: TraceRequest },
    /// Times Sunrise's own render passes on the GPU (`detail`: their parts and counters too).
    GpuPasses { mode: Option<GpuPassMode> },
    /// Draws the world's sections one draw each (`flat`) or from one indirect buffer.
    SectionDraws { mode: Option<SectionDrawMode> },
    /// The section vertex layout.
    SectionLayout { mode: SectionLayoutMode },
    /// Culls hidden sections on the CPU.
    SectionCull { mode: Option<OnOff> },
    /// Culls the section sides that face away from the camera.
    SectionSides { mode: Option<OnOff> },
    /// The GPU culling setting, for this session (not saved).
    GpuCulling { mode: Option<OnOffAuto> },
    /// The Parallel Tick setting, for this session (not saved).
    ParallelTick { mode: Option<OnOffAuto> },
    /// A shader pack's first frames on a set clock, the last written as a PNG (`SUNRISE_STILL`).
    ScreenshotSequence { request: SequenceRequest },
    /// The renderer's scene and meshes written to a folder, or the switch that keeps them.
    RenderCapture { request: CaptureRequest },
    /// Holds simulation and player packets at a control-fixture barrier.
    ServerHold { held: bool },
    /// Stalls the window thread (0 to 5000 ms), leaving every other thread running.
    Stall { millis: u64 },
    /// The sculk listeners and the warden's warning, or a sculk test action.
    Sculk {
        #[serde(default)]
        request: SculkRequest,
    },
    /// Damages the dragon's head as the player would.
    DragonHurt { amount: f32 },
    /// Opens a villager trading menu with the world's offers for that profession.
    Trade {
        profession: String,
        #[serde(default = "default_trade_level")]
        level: i32,
        /// The villager type, `minecraft:plains` when unset.
        #[serde(default)]
        variant: Option<String>,
    },
    /// Opens the nearest horse's, donkey's or mule's inventory.
    MountMenu {
        #[serde(default)]
        tame: bool,
        #[serde(default)]
        chest: bool,
    },
    /// Play with Friends: share the world, stop sharing it, or its state.
    Friends { request: FriendsRequest },

    /// From the title screen: opens the world in `saves/FOLDER`, creating it with `seed`.
    OpenWorld {
        folder: String,
        #[serde(default)]
        seed: Option<i64>,
        #[serde(default)]
        creative: bool,
    },
    /// From the title screen: joins a server (offline mode) as `name`, the player's name by default.
    Connect {
        address: String,
        #[serde(default)]
        name: Option<String>,
    },
    /// Leaves the server for the server list.
    Disconnect,
    /// Moves the player.
    Tp { at: [f64; 3] },
    /// Sets the view direction in degrees.
    Look { yaw: f32, pitch: f32 },
    /// Sets the time of day.
    Time { ticks: i64 },
    /// Runs a command as the player would, without the chat screen; single player's runs on its
    /// server thread's console and answers with its outcome.
    Command { command: String },
    /// Sends a chat line or a `/command` as if typed into the chat screen.
    Chat { text: String },
    /// The newest chat lines.
    ChatLog {
        #[serde(default = "default_chat_lines")]
        lines: usize,
    },
    /// Presses, releases, taps or repeats a key by its control name (`w`, `space`, `esc`, `f3`...).
    Key { key: String, action: KeyAction },
    /// Clicks at a window pixel, as a mouse would.
    ClickAt {
        x: f32,
        y: f32,
        #[serde(default)]
        right: bool,
    },
    /// Opens the player's inventory from the playing screen.
    OpenInventory,
    /// Opens the pause menu from the playing screen.
    Pause,
    /// Leaves the pause menu.
    Resume,
    /// Answers once the world has ticked `ticks` more times.
    Wait { ticks: u64 },
    /// Opens an options page (`main` by default).
    Options {
        #[serde(default)]
        page: Option<String>,
    },
    /// Saves and quits the game.
    Quit,
}

fn default_pitch() -> f32 {
    10.0
}

fn default_trade_level() -> i32 {
    1
}

fn default_chat_lines() -> usize {
    10
}

/// `gpu-passes`'s modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuPassMode {
    On,
    Detail,
    Off,
}

/// `section-draws`'s modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SectionDrawMode {
    Flat,
    Indirect,
}

/// `section-layout`'s layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SectionLayoutMode {
    Compact,
    Wide,
}

/// A switch that is on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnOff {
    On,
    Off,
}

/// A setting that is on, off or decided by the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnOffAuto {
    On,
    Off,
    Auto,
}

/// `trace`'s requests.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TraceRequest {
    /// Whether a trace is being written, and where.
    Status,
    /// Ends the trace; answered once its file is written.
    Stop,
    /// Starts writing `file`, for `seconds` (1 to the longest capture window) or until `stop`.
    Start {
        file: String,
        #[serde(default)]
        seconds: Option<u32>,
    },
}

/// `screenshot-sequence`'s requests.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SequenceRequest {
    /// Draws `frames` frames (1 to 10000) `step_ms` apart on the pack's clock; answered once the
    /// last is written to `path`.
    Start {
        frames: u32,
        step_ms: f64,
        path: PathBuf,
    },
    /// Ends the running sequence.
    Cancel,
}

/// `render-capture`'s requests.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureRequest {
    /// Whether the renderer keeps the copies a capture writes.
    Keeping,
    /// Keeps the copies (every section is meshed again into them).
    On,
    /// Stops keeping them.
    Off,
    /// Writes the scene to `dir`; answered once it is written.
    Write { dir: PathBuf },
}

/// `sculk`'s requests.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SculkRequest {
    /// The listeners, the warning level and the darkness blend.
    #[default]
    Status,
    /// A mob dying at `at` with `amount` experience (the nearest catalyst takes it).
    Charge { at: [i32; 3], amount: i32 },
    /// Sets the player's warden warning level.
    Warn { level: i32 },
    /// Ends every warden's minute of calm.
    Dig,
}

impl SculkRequest {
    /// The words the server thread's sculk control reads (`sculk_control_common`).
    pub fn words(&self) -> Vec<String> {
        let mut words = vec!["sculk".to_owned()];
        match self {
            Self::Status => {}
            Self::Charge { at, amount } => {
                words.push("charge".into());
                words.extend(at.iter().map(i32::to_string));
                words.push(amount.to_string());
            }
            Self::Warn { level } => words.extend(["warn".into(), level.to_string()]),
            Self::Dig => words.push("dig".into()),
        }
        words
    }
}

/// `friends`'s requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FriendsRequest {
    /// Shares the open world.
    Host,
    /// Stops sharing it.
    Stop,
    /// The sharing state, its code, its paths and its guests.
    Status,
}

/// How a key is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyAction {
    Down,
    Up,
    Tap,
    Repeat,
}

impl KeyAction {
    pub fn word(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Up => "up",
            Self::Tap => "tap",
            Self::Repeat => "repeat",
        }
    }
}

impl Step {
    /// The name of the control command the step replaces (`bench`, `section-draws`...): what a
    /// running screenshot sequence lets through, and the start of [`Step`]'s `Display`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Memory => "memory",
            Self::Stats { .. } => "stats",
            Self::Bench { .. } => "bench",
            Self::Fly { .. } => "fly",
            Self::Profile(_) => "profile",
            Self::Trace { .. } => "trace",
            Self::GpuPasses { .. } => "gpu-passes",
            Self::SectionDraws { .. } => "section-draws",
            Self::SectionLayout { .. } => "section-layout",
            Self::SectionCull { .. } => "section-cull",
            Self::SectionSides { .. } => "section-sides",
            Self::GpuCulling { .. } => "gpu-culling",
            Self::ParallelTick { .. } => "parallel-tick",
            Self::ScreenshotSequence { .. } => "screenshot-sequence",
            Self::RenderCapture { .. } => "render-capture",
            Self::ServerHold { .. } => "server-hold",
            Self::Stall { .. } => "stall",
            Self::Sculk { .. } => "sculk",
            Self::DragonHurt { .. } => "dragon-hurt",
            Self::Trade { .. } => "trade",
            Self::MountMenu { .. } => "mount-menu",
            Self::Friends { .. } => "friends",
            Self::OpenWorld { .. } => "open",
            Self::Connect { .. } => "connect",
            Self::Disconnect => "disconnect",
            Self::Tp { .. } => "tp",
            Self::Look { .. } => "look",
            Self::Time { .. } => "time",
            Self::Command { .. } => "command",
            Self::Chat { .. } => "chat",
            Self::ChatLog { .. } => "chat-log",
            Self::Key { .. } => "key",
            Self::ClickAt { .. } => "click-at",
            Self::OpenInventory => "open-inventory",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Wait { .. } => "wait",
            Self::Options { .. } => "options",
            Self::Quit => "quit",
        }
    }
}

/// The step as JSON, for errors and logs: the reports name the step they answer this way.
impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match serde_json::to_string(self) {
            Ok(json) => f.write_str(&json),
            Err(_) => f.write_str(self.name()),
        }
    }
}

/// What a step answers with: the JSON its control command replied with, field for field.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum Report {
    /// `{"ok": true}`.
    Done(Done),
    Status(Status),
    Memory(Memory),
    /// `stats`, `bench` and `fly`.
    Frames(FrameSummary),
    /// `profile` and `trace`.
    Capture(Capture),
    GpuPasses(GpuPasses),
    SectionDraws(SectionDraws),
    SectionLayout(SectionLayout),
    SectionCull(SectionCull),
    SectionSides(SectionSides),
    GpuCulling(GpuCulling),
    ParallelTick(ParallelTick),
    /// A screenshot sequence's or a render capture's written files.
    Written(Written),
    SequenceCancelled(SequenceCancelled),
    CaptureKeeping(CaptureKeeping),
    Sculk(Sculk),
    FriendsHost(FriendsHost),
    FriendsStatus(FriendsStatus),
    /// `command`'s and `chat`'s outcome and the chat lines it left.
    Chat(ChatReply),
    ChatLog(ChatLog),
    /// A step that also names the screen it left open (`click-at`, `pause`, `open-inventory`).
    Screen(ScreenReply),
    Waited(Waited),
}

/// `{"ok": true}`, the reply of a step that only acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    pub ok: bool,
}

impl Done {
    pub const OK: Self = Self { ok: true };
}

macro_rules! value_report {
    ($($(#[$doc:meta])* $name:ident,)*) => {$(
        $(#[$doc])*
        ///
        /// Built by the engine function the step calls, as that function builds it.
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Value);

        impl $name {
            /// The report's fields.
            pub fn value(&self) -> &Value {
                &self.0
            }
        }
    )*};
}

value_report! {
    /// `status`: the game's state and every subsystem's census.
    Status,
    /// `memory`.
    Memory,
    /// A frame summary: counts, percentiles, phases, and with `raw` every frame's times
    /// (`frame_ms`, `cpu_ms`, `gpu_ms`); `gpu_passes` while the passes are timed.
    FrameSummary,
    /// A capture's start, stop, status or mark.
    Capture,
    /// `gpu-passes`: the switches and what detail can show on this device.
    GpuPasses,
    /// The files a screenshot sequence or a render capture wrote.
    Written,
    /// `sculk`.
    Sculk,
    /// `friends status`.
    FriendsStatus,
    /// `command` and `chat`.
    ChatReply,
    /// A step's outcome with the screen it left open.
    ScreenReply,
}

/// `section-draws`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionDraws {
    pub ok: bool,
    pub flat: bool,
}

/// `section-layout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionLayout {
    pub ok: bool,
    pub compact: bool,
}

/// `section-cull`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionCull {
    pub ok: bool,
    pub cull: bool,
}

/// `section-sides`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionSides {
    pub ok: bool,
    pub sides: bool,
}

/// `gpu-culling`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuCulling {
    pub ok: bool,
    /// Whether the renderer culls on the GPU now.
    pub gpu_culling: bool,
    /// The setting: `on`, `off` or `auto`.
    pub mode: String,
    /// Auto's state: `watching`, `trial` or `kept`.
    pub auto: String,
}

/// `parallel-tick`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParallelTick {
    pub ok: bool,
    /// `off`, `auto`, `on`, or `forced` by the environment.
    pub setting: String,
    /// Whether the next tick shares its work.
    pub on: bool,
    /// Auto's state: `watching`, `trial` or `kept`.
    pub auto: String,
}

/// `screenshot-sequence cancel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceCancelled {
    pub ok: bool,
    /// Whether a sequence was running.
    pub cancelled: bool,
}

/// `render-capture`, `on` and `off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureKeeping {
    pub ok: bool,
    pub keeping: bool,
}

/// `friends host`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendsHost {
    pub ok: bool,
    pub lan_port: Option<u16>,
}

/// `wait`: the world's tick count when it answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waited {
    pub ok: bool,
    pub ticks: u64,
}

/// `chat-log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatLog {
    pub chat: Vec<String>,
}

/// A step's answer: its report, or why the game refused it.
pub type Answer = Result<Report, String>;

/// A step on its way to the game thread, with where its answer goes.
pub struct Call {
    pub step: Step,
    pub reply: Sender<Answer>,
}

/// The sending half: any thread may hold one, and every call waits for its answer.
#[derive(Clone)]
pub struct Client {
    calls: Sender<Call>,
}

impl Client {
    /// Sends `step` and waits up to `timeout` for its answer. A flight or a load answers when it
    /// ends, so the timeout is the longest the caller will wait for one.
    pub fn call(&self, step: Step, timeout: Duration) -> Answer {
        let (reply, answer) = mpsc::channel();
        self.calls
            .send(Call { step, reply })
            .map_err(|_| "the game has exited".to_owned())?;
        match answer.recv_timeout(timeout) {
            Ok(answer) => answer,
            Err(mpsc::RecvTimeoutError::Timeout) => Err("no answer in time".to_owned()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("the game dropped the step unanswered".to_owned())
            }
        }
    }
}

/// The receiving half, held by the game thread, which takes the steps between frames.
pub struct Queue {
    calls: Receiver<Call>,
}

impl Queue {
    /// The next step waiting, if any; never blocks.
    pub fn try_recv(&self) -> Option<Call> {
        self.calls.try_recv().ok()
    }

    /// The next step, waiting for one: a fake game's loop in tests.
    #[cfg(test)]
    pub(crate) fn recv(&self) -> Option<Call> {
        self.calls.recv().ok()
    }
}

/// A Driver's two halves.
pub fn channel() -> (Client, Queue) {
    let (calls, receiver) = mpsc::channel();
    (Client { calls }, Queue { calls: receiver })
}

static INSTALLED: OnceLock<Mutex<Option<Queue>>> = OnceLock::new();

/// Hands the game started next in this process a queue to take its steps from: the `sunrise-dev`
/// binary's, before it starts the game. `Err` gives it back when one was already handed over.
pub fn install(queue: Queue) -> Result<(), Queue> {
    let slot = INSTALLED.get_or_init(|| Mutex::new(None));
    let mut slot = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        return Err(queue);
    }
    *slot = Some(queue);
    Ok(())
}

/// The installed queue, once: the game takes it as it starts.
pub fn take_installed() -> Option<Queue> {
    INSTALLED
        .get()?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON a harness writes is the step it means: the tag, the kebab-case names and the
    /// defaults of the fields it leaves out.
    #[test]
    fn steps_read_from_the_json_harnesses_write() {
        let step = |json: &str| serde_json::from_str::<Step>(json).unwrap();
        assert_eq!(
            step(r#"{"step": "bench", "seconds": 4}"#),
            Step::Bench {
                seconds: 4.0,
                raw: false
            }
        );
        assert_eq!(
            step(
                r#"{"step": "fly", "from": [1, 2, 3], "to": [4, 5, 6], "seconds": 12, "raw": true}"#
            ),
            Step::Fly {
                from: [1.0, 2.0, 3.0],
                to: [4.0, 5.0, 6.0],
                seconds: 12.0,
                pitch: 10.0,
                raw: true
            }
        );
        assert_eq!(
            step(r#"{"step": "section-draws", "mode": "indirect"}"#),
            Step::SectionDraws {
                mode: Some(SectionDrawMode::Indirect)
            }
        );
        assert_eq!(
            step(r#"{"step": "gpu-culling"}"#),
            Step::GpuCulling { mode: None }
        );
        assert_eq!(
            step(r#"{"step": "profile", "side": "client", "request": "status"}"#),
            Step::Profile(ProfileRequest {
                side: Some(ProfileSide::Client),
                request: ProfileAction::Status
            })
        );
        assert_eq!(
            step(r#"{"step": "profile", "side": null, "request": {"start": {"seconds": 30}}}"#),
            Step::Profile(ProfileRequest {
                side: None,
                request: ProfileAction::Start(StartOptions {
                    seconds: Some(30),
                    ..StartOptions::default()
                })
            })
        );
        assert_eq!(
            step(r#"{"step": "friends", "request": "host"}"#),
            Step::Friends {
                request: FriendsRequest::Host
            }
        );
        assert_eq!(
            step(r#"{"step": "sculk"}"#),
            Step::Sculk {
                request: SculkRequest::Status
            }
        );
        assert!(serde_json::from_str::<Step>(r#"{"step": "teleport"}"#).is_err());
    }

    /// Each report serializes to the reply its control command gave.
    #[test]
    fn reports_serialize_to_the_commands_replies() {
        let json = |report: Report| serde_json::to_value(report).unwrap();
        assert_eq!(
            json(Report::Done(Done::OK)),
            serde_json::json!({"ok": true})
        );
        assert_eq!(
            json(Report::SectionDraws(SectionDraws {
                ok: true,
                flat: false
            })),
            serde_json::json!({"ok": true, "flat": false})
        );
        assert_eq!(
            json(Report::GpuCulling(GpuCulling {
                ok: true,
                gpu_culling: true,
                mode: "auto".into(),
                auto: "trial".into()
            })),
            serde_json::json!({"ok": true, "gpu_culling": true, "mode": "auto", "auto": "trial"})
        );
        assert_eq!(
            json(Report::Frames(FrameSummary(
                serde_json::json!({"frames": 3})
            ))),
            serde_json::json!({"frames": 3})
        );
    }

    #[test]
    fn sculk_requests_are_the_words_the_server_reads() {
        assert_eq!(SculkRequest::Status.words(), ["sculk"]);
        assert_eq!(
            SculkRequest::Charge {
                at: [1, -2, 3],
                amount: 5
            }
            .words(),
            ["sculk", "charge", "1", "-2", "3", "5"]
        );
        assert_eq!(
            SculkRequest::Warn { level: 2 }.words(),
            ["sculk", "warn", "2"]
        );
        assert_eq!(SculkRequest::Dig.words(), ["sculk", "dig"]);
    }

    /// A call answers with what the game thread sent, and says so when the game is gone.
    #[test]
    fn a_call_waits_for_its_answer() {
        let (client, queue) = channel();
        let game = std::thread::spawn(move || {
            let call = loop {
                if let Some(call) = queue.try_recv() {
                    break call;
                }
                std::thread::yield_now();
            };
            assert_eq!(call.step, Step::Memory);
            let _ = call.reply.send(Err("refused".into()));
        });
        assert_eq!(
            client.call(Step::Memory, Duration::from_secs(60)),
            Err("refused".to_owned())
        );
        game.join().unwrap();
        assert_eq!(
            client.call(Step::Status, Duration::from_secs(60)),
            Err("the game has exited".to_owned())
        );
    }
}
