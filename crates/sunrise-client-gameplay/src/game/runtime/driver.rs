//! The engine's typed Driver (sunrise#7300, R2 and R3): the diagnostics and world steps of
//! [`sunrise_sim::driver`], run on the game thread over the engine functions their control
//! commands call. `--benchmark` and the `sunrise-dev` binary hand the game a
//! [`sunrise_sim::driver::Queue`]; the frame loop takes its steps where it takes the control
//! socket's lines ([`ClientGame::poll_driver`]), and answers the ones that finish on a later
//! frame (a flight, a bench, a capture stop, a screenshot sequence) when they do.

use super::Screen;
use super::event_loop::EventLoopCtl;
use crate::game::ClientGame;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use sunrise_client::held::Source;
use sunrise_core::geometry::Vec3;
use sunrise_game_data::Result;
use sunrise_gameplay_common::game::integrated_link::NO_ANSWER;
use sunrise_gameplay_common::game::owner_link::{ControlRequest, OwnerRequest};
use sunrise_sim::driver::{
    Answer, CaptureKeeping, CaptureRequest, ChatLog, ChatReply, Done, FrameSummary, GpuCulling,
    GpuPassMode, GpuPasses, KeyAction, Memory, OnOff, OnOffAuto, ParallelTick, ProfileRequest,
    Queue, Report, ScreenReply, Sculk, SculkRequest, SectionCull, SectionDrawMode, SectionDraws,
    SectionLayout, SectionLayoutMode, SectionSides, SequenceCancelled, SequenceRequest, Status,
    Step, TraceRequest, Waited, Written,
};
use winit::{event::MouseButton, keyboard::KeyCode};

/// Where a frame summary goes when its bench or flight ends: the Driver step's answer.
pub(in crate::game) struct Responder(pub(in crate::game) Sender<Answer>);

impl Responder {
    pub(in crate::game) fn frames(self, summary: Value) {
        let _ = self.0.send(Ok(Report::Frames(FrameSummary(summary))));
    }
}

/// The queue a driven game takes its steps from, and the steps still waiting for their frame.
pub(in crate::game) struct DriverHost {
    queue: Queue,
    waiting: Vec<Waiting>,
}

impl DriverHost {
    pub(in crate::game) fn new(queue: Queue) -> Self {
        Self {
            queue,
            waiting: Vec::new(),
        }
    }
}

/// A step answered on a later frame.
struct Waiting {
    reply: Sender<Answer>,
    until: Until,
}

enum Until {
    /// The engine function sends its reply on this channel when its work ends (a capture
    /// stopped, a sequence or a render capture written), and `report` names it.
    Engine {
        reply: Receiver<String>,
        report: fn(Value) -> Report,
    },
    /// The world reaches this tick.
    Tick(u64),
}

/// The typed facade: one method per step, each over the engine function its control command
/// calls. Borrow it with [`ClientGame::driver`].
pub(in crate::game) struct Driver<'g, 'a> {
    game: &'g mut ClientGame<'a>,
}

impl<'a> ClientGame<'a> {
    pub(in crate::game) fn driver(&mut self) -> Driver<'_, 'a> {
        Driver { game: self }
    }

    /// Whether something outside the player drives the game (a game started for an agent, or a
    /// Driver): losing the window's focus then neither pauses it nor drops the keys it holds.
    pub(in crate::game::client_side) fn driven(&self) -> bool {
        self.common.options.control.is_some() || self.client.driver.0.is_some()
    }

    /// Once a frame: answers the waiting steps whose work ended, then runs the new ones.
    pub(in crate::game::client_side) fn poll_driver(&mut self, event_loop: &dyn EventLoopCtl) {
        let Some(mut host) = self.client.driver.0.take() else {
            return;
        };
        let ticks = self.common.ticks;
        host.waiting.retain(|waiting| {
            let answer = match &waiting.until {
                Until::Tick(tick) if ticks >= *tick => {
                    Ok(Report::Waited(Waited { ok: true, ticks }))
                }
                Until::Tick(_) => return true,
                Until::Engine { reply, report } => match reply.try_recv() {
                    Ok(text) => engine_answer(&text, *report),
                    Err(mpsc::TryRecvError::Empty) => return true,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("the game dropped the step unanswered".to_owned())
                    }
                },
            };
            let _ = waiting.reply.send(answer);
            false
        });
        while let Some(call) = host.queue.try_recv() {
            self.run_step(call.step, call.reply, &mut host, event_loop);
            // The next step waits for the save.
            if self.client.pending_save.0.is_some() {
                break;
            }
        }
        self.client.driver.0 = Some(host);
    }

    fn run_step(
        &mut self,
        step: Step,
        reply: Sender<Answer>,
        host: &mut DriverHost,
        event_loop: &dyn EventLoopCtl,
    ) {
        let answer = self.answer_step(step, &reply, host, event_loop);
        // After each step: the title screen's mode follows what the step did.
        self.settle_title_mode();
        match answer {
            Ok(Some(report)) => {
                let _ = reply.send(Ok(report));
            }
            // Answered later, by its frame.
            Ok(None) => {}
            Err(e) => {
                let _ = reply.send(Err(e.to_string()));
            }
        }
    }

    fn answer_step(
        &mut self,
        step: Step,
        reply: &Sender<Answer>,
        host: &mut DriverHost,
        event_loop: &dyn EventLoopCtl,
    ) -> Result<Option<Report>> {
        self.screenshot_sequence_gate(Some(step.name()))?;
        if self.client.pending_save.0.is_some() && step != Step::Quit {
            return Err("a world save is in progress".into());
        }
        // A step whose engine function answers on a later frame, on its own channel.
        let mut later =
            |game: &mut Self,
             run: &mut dyn FnMut(&mut Self, &Sender<String>) -> Result<Option<Value>>,
             report: fn(Value) -> Report|
             -> Result<Option<Report>> {
                let (engine, answer) = mpsc::channel();
                match run(game, &engine)? {
                    Some(value) => Ok(Some(report(value))),
                    None => {
                        host.waiting.push(Waiting {
                            reply: reply.clone(),
                            until: Until::Engine {
                                reply: answer,
                                report,
                            },
                        });
                        Ok(None)
                    }
                }
            };
        let mut driver = self.driver();
        let report = match step {
            Step::Status => Report::Status(driver.status()),
            Step::Memory => Report::Memory(driver.memory()),
            Step::Stats { reset, raw } => Report::Frames(driver.stats(reset, raw)),
            Step::Bench { seconds, raw } => {
                driver.bench(seconds, raw, Responder(reply.clone()))?;
                return Ok(None);
            }
            Step::Fly {
                from,
                to,
                seconds,
                pitch,
                raw,
            } => {
                driver.fly(from, to, seconds, pitch, raw, Responder(reply.clone()))?;
                return Ok(None);
            }
            Step::Profile(request) => {
                return later(
                    self,
                    &mut |game, engine| game.driver().profile(request.clone(), engine),
                    |v| Report::Capture(sunrise_sim::driver::Capture(v)),
                );
            }
            Step::Trace { request } => {
                return later(
                    self,
                    &mut |game, engine| game.driver().trace(request.clone(), engine),
                    |v| Report::Capture(sunrise_sim::driver::Capture(v)),
                );
            }
            Step::GpuPasses { mode } => Report::GpuPasses(driver.gpu_passes(mode)),
            Step::SectionDraws { mode } => Report::SectionDraws(driver.section_draws(mode)?),
            Step::SectionLayout { mode } => Report::SectionLayout(driver.section_layout(mode)?),
            Step::SectionCull { mode } => Report::SectionCull(driver.section_cull(mode)?),
            Step::SectionSides { mode } => Report::SectionSides(driver.section_sides(mode)?),
            Step::GpuCulling { mode } => Report::GpuCulling(driver.gpu_culling(mode)?),
            Step::ParallelTick { mode } => Report::ParallelTick(driver.parallel_tick(mode)),
            Step::ScreenshotSequence {
                request: SequenceRequest::Cancel,
            } => Report::SequenceCancelled(driver.cancel_screenshot_sequence()),
            Step::ScreenshotSequence {
                request:
                    SequenceRequest::Start {
                        frames,
                        step_ms,
                        path,
                    },
            } => {
                return later(
                    self,
                    &mut |game, engine| {
                        game.driver()
                            .screenshot_sequence(frames, step_ms, path.clone(), engine)
                            .map(|()| None)
                    },
                    |v| Report::Written(Written(v)),
                );
            }
            Step::RenderCapture {
                request: CaptureRequest::Write { dir },
            } => {
                return later(
                    self,
                    &mut |game, engine| {
                        game.driver()
                            .write_render_capture(dir.clone(), engine)
                            .map(|()| None)
                    },
                    |v| Report::Written(Written(v)),
                );
            }
            Step::RenderCapture { request } => {
                Report::CaptureKeeping(driver.render_capture(&request)?)
            }
            Step::ServerHold { held } => Report::Done(driver.server_hold(held)?),
            Step::Stall { millis } => Report::Done(driver.stall(millis)?),
            Step::Sculk { request } => Report::Sculk(driver.sculk(&request)?),
            Step::DragonHurt { amount } => Report::Done(driver.dragon_hurt(amount)?),
            Step::Trade {
                profession,
                level,
                variant,
            } => Report::Done(driver.trade(&profession, level, variant.as_deref())?),
            Step::MountMenu { tame, chest } => Report::Done(driver.mount_menu(tame, chest)?),
            Step::Friends { request } => driver.friends(request)?,
            Step::OpenWorld {
                folder,
                seed,
                creative,
            } => Report::Done(driver.open_world(&folder, seed, creative)?),
            Step::Connect { address, name } => {
                Report::Done(driver.connect(&address, name.as_deref())?)
            }
            Step::Disconnect => Report::Done(driver.disconnect()?),
            Step::Tp { at } => Report::Done(driver.tp(at)?),
            Step::Look { yaw, pitch } => Report::Done(driver.look(yaw, pitch)),
            Step::Time { ticks } => Report::Done(driver.time(ticks)?),
            Step::Command { command } => Report::Chat(driver.command(&command)?),
            Step::Chat { text } => Report::Chat(driver.chat(&text)?),
            Step::ChatLog { lines } => Report::ChatLog(driver.chat_log(lines)),
            Step::Key { key, action } => Report::Done(driver.key(&key, action, event_loop)?),
            Step::ClickAt { x, y, right } => {
                Report::Screen(driver.click_at(x, y, right, event_loop)?)
            }
            Step::OpenInventory => Report::Screen(driver.open_inventory()?),
            Step::Pause => Report::Screen(driver.pause()?),
            Step::Resume => Report::Done(driver.resume()),
            Step::Wait { ticks } => {
                let until = driver.wait(ticks)?;
                host.waiting.push(Waiting {
                    reply: reply.clone(),
                    until: Until::Tick(until),
                });
                return Ok(None);
            }
            Step::Options { page } => Report::Done(driver.options(page.as_deref())?),
            Step::Quit => Report::Done(driver.quit()?),
            // `Step` is the engine's own vocabulary: a new step is answered here first.
            #[allow(unreachable_patterns)]
            other => return Err(format!("{} is not a step this game runs", other.name()).into()),
        };
        Ok(Some(report))
    }
}

/// An engine function's JSON reply as the step's report; `{"error": ...}` is a refusal.
fn engine_answer(text: &str, report: fn(Value) -> Report) -> Answer {
    let value: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    match value.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(report(value)),
    }
}

/// An options page by its control name.
pub(in crate::game::client_side) fn options_page(
    name: &str,
) -> Result<sunrise_client::options_ui::Page> {
    use sunrise_client::options_ui::Page;
    Ok(match name {
        "main" => Page::Main,
        "video" => Page::Video,
        "sound" => Page::Sound,
        "controls" => Page::Controls,
        "keybinds" => Page::KeyBinds,
        "mouse" => Page::Mouse,
        "chat" => Page::Chat,
        "accessibility" => Page::Accessibility,
        "language" => Page::Language,
        "font" => Page::Font,
        "packs" => Page::Packs,
        "mods" => Page::Mods,
        "shader-packs" => Page::ShaderPacks,
        "extras" => Page::Extras,
        "credits" => Page::Credits,
        "sunrise" => Page::Sunrise,
        other => return Err(format!("unknown options page {other}").into()),
    })
}

impl Driver<'_, '_> {
    /// The game's state and every subsystem's census.
    pub(in crate::game) fn status(&self) -> Status {
        Status(self.game.control_status())
    }

    pub(in crate::game) fn memory(&self) -> Memory {
        use sunrise_gameplay_common::game::memory_common::MemoryCommonGameExt1 as _;
        Memory(self.game.memory_value())
    }

    /// The frame summary since the last reset; `raw` adds every frame's times, and `reset`
    /// starts the next summary after this one.
    pub(in crate::game) fn stats(&mut self, reset: bool, raw: bool) -> FrameSummary {
        let mut summary = self.game.summary_with_passes();
        if raw {
            self.game.add_raw_series(&mut summary);
        }
        if reset {
            self.game.reset_frame_stats();
        }
        FrameSummary(summary)
    }

    /// Resets the frame statistics; `reply` gets the summary `seconds` later.
    pub(in crate::game) fn bench(
        &mut self,
        seconds: f64,
        raw: bool,
        reply: Responder,
    ) -> Result<()> {
        let game = &mut *self.game;
        // `Duration::from_secs_f64` panics on a negative, NaN or huge number.
        if !(seconds.is_finite() && (0.0..=86_400.0).contains(&seconds)) {
            return Err("bench takes 0 to 86400 seconds".into());
        }
        if game.client.pending_bench.0.is_some() {
            return Err("a benchmark is already running".into());
        }
        game.reset_frame_stats();
        game.client.pending_bench.0 = Some((
            Instant::now() + Duration::from_secs_f64(seconds),
            reply,
            raw,
        ));
        Ok(())
    }

    /// Flies the camera from `from` to `to`; `reply` gets the flight's summary when it lands.
    pub(in crate::game) fn fly(
        &mut self,
        from: [f64; 3],
        to: [f64; 3],
        seconds: f64,
        pitch: f32,
        raw: bool,
        reply: Responder,
    ) -> Result<()> {
        let game = &mut *self.game;
        game.require_world()?;
        if game.client.flight.0.is_some() || game.client.pending_bench.0.is_some() {
            return Err("a benchmark is already running".into());
        }
        if raw {
            game.common
                .world
                .block_entities
                .take_column_unload_entries();
        }
        game.reset_frame_stats();
        game.client.flight.0 = Some(super::control::Flight {
            from: Vec3::new(from[0], from[1], from[2]),
            to: Vec3::new(to[0], to[1], to[2]),
            pitch,
            started: Instant::now(),
            seconds: seconds.max(0.1),
            raw,
            upload_queue_work: [0; 2],
            mesh_uploads: [0; 2],
            reply,
            tick_ms: Vec::new(),
        });
        Ok(())
    }

    /// A capture's request; `None` while a stop waits for its file, which `reply` then gets.
    pub(in crate::game) fn profile(
        &mut self,
        request: ProfileRequest,
        reply: &Sender<String>,
    ) -> Result<Option<Value>> {
        request.check()?;
        self.game
            .run_profile_request(request, reply, sunrise_perf_format::v1::Trigger::Ctl)
    }

    /// A trace's request; `None` while a stop waits for its file, which `reply` then gets.
    pub(in crate::game) fn trace(
        &mut self,
        request: TraceRequest,
        reply: &Sender<String>,
    ) -> Result<Option<Value>> {
        if let TraceRequest::Start {
            seconds: Some(seconds),
            ..
        } = request
        {
            super::profile_capture::trace_seconds(seconds)?;
        }
        self.game.run_trace(request, reply)
    }

    pub(in crate::game) fn gpu_passes(&mut self, mode: Option<GpuPassMode>) -> GpuPasses {
        let game = &mut *self.game;
        (game.client.gpu_passes, game.client.gpu_pass_detail) = super::control::gpu_pass_switches(
            mode,
            (game.client.gpu_passes, game.client.gpu_pass_detail),
        );
        let support = game
            .client
            .renderer
            .0
            .as_ref()
            .and_then(|r| r.pass_detail_support());
        GpuPasses(super::control::gpu_passes_reply(
            game.client.gpu_passes,
            game.client.gpu_pass_detail,
            support,
        ))
    }

    pub(in crate::game) fn section_draws(
        &mut self,
        mode: Option<SectionDrawMode>,
    ) -> Result<SectionDraws> {
        let r = self.game.client.renderer.0.as_mut().ok_or("no renderer")?;
        match mode {
            None => {}
            Some(SectionDrawMode::Flat) => r.set_flat_draws(true)?,
            Some(SectionDrawMode::Indirect) => r.set_flat_draws(false)?,
        }
        Ok(SectionDraws {
            ok: true,
            flat: r.flat_draws(),
        })
    }

    pub(in crate::game) fn section_layout(
        &mut self,
        mode: SectionLayoutMode,
    ) -> Result<SectionLayout> {
        let r = self.game.client.renderer.0.as_mut().ok_or("no renderer")?;
        let compact = r.set_packed_layout(mode == SectionLayoutMode::Compact);
        Ok(SectionLayout { ok: true, compact })
    }

    pub(in crate::game) fn section_cull(&mut self, mode: Option<OnOff>) -> Result<SectionCull> {
        let r = self.game.client.renderer.0.as_mut().ok_or("no renderer")?;
        if let Some(mode) = mode {
            r.set_section_cull(mode == OnOff::On)?;
        }
        Ok(SectionCull {
            ok: true,
            cull: r.section_cull(),
        })
    }

    pub(in crate::game) fn section_sides(&mut self, mode: Option<OnOff>) -> Result<SectionSides> {
        let r = self.game.client.renderer.0.as_mut().ok_or("no renderer")?;
        if let Some(mode) = mode {
            r.set_section_sides(mode == OnOff::On);
        }
        Ok(SectionSides {
            ok: true,
            sides: r.section_sides(),
        })
    }

    /// The GPU culling setting for this session; refused, with the reason, where it isn't offered.
    pub(in crate::game) fn gpu_culling(&mut self, mode: Option<OnOffAuto>) -> Result<GpuCulling> {
        let game = &mut *self.game;
        let r = game.client.renderer.0.as_mut().ok_or("no renderer")?;
        if let Some(mode) = mode {
            if let Some(why) = r.gpu_culling_offer().reason() {
                return Err(why.into());
            }
            // Auto starts from off and decides from the frames that follow.
            game.client.gpu_culling_auto.reset();
            r.set_gpu_culling(mode == OnOffAuto::On)?;
            // Settings changes and new renderers keep this unsaved choice.
            game.client.settings.sunrise.gpu_culling = match mode {
                OnOffAuto::On => sunrise_client::graphics::GpuCullingMode::On,
                OnOffAuto::Auto => sunrise_client::graphics::GpuCullingMode::Auto,
                OnOffAuto::Off => sunrise_client::graphics::GpuCullingMode::Off,
            };
        }
        Ok(GpuCulling {
            ok: true,
            gpu_culling: r.gpu_culling(),
            mode: game.client.settings.sunrise.gpu_culling.name().into(),
            auto: game.client.gpu_culling_auto.state().into(),
        })
    }

    /// The Parallel Tick setting for this session, as its switch sets it; not saved.
    pub(in crate::game) fn parallel_tick(&mut self, mode: Option<OnOffAuto>) -> ParallelTick {
        use sunrise_client::graphics::ParallelTickMode as Mode;
        if let Some(mode) = mode {
            let game = &mut *self.game;
            game.client.settings.sunrise.parallel_tick = match mode {
                OnOffAuto::On => Mode::On,
                OnOffAuto::Auto => Mode::Auto,
                OnOffAuto::Off => Mode::Off,
            };
            sunrise_sim::parallel::set_setting(game.client.settings.sunrise.parallel_tick);
        }
        let (setting, on, auto) = sunrise_sim::parallel::status();
        ParallelTick {
            ok: true,
            setting: setting.into(),
            on,
            auto: auto.into(),
        }
    }

    pub(in crate::game) fn screenshot_sequence(
        &mut self,
        frames: u32,
        step_ms: f64,
        path: std::path::PathBuf,
        reply: &Sender<String>,
    ) -> Result<()> {
        self.game
            .start_screenshot_sequence(frames, step_ms, path, reply)
    }

    pub(in crate::game) fn cancel_screenshot_sequence(&mut self) -> SequenceCancelled {
        let running = self.game.client.screenshot_sequence.0.is_some();
        self.game.end_screenshot_sequence(Err("cancelled".into()));
        SequenceCancelled {
            ok: true,
            cancelled: running,
        }
    }

    /// Whether the renderer keeps the copies a capture writes, after switching it.
    pub(in crate::game) fn render_capture(
        &mut self,
        request: &CaptureRequest,
    ) -> Result<CaptureKeeping> {
        let game = &mut *self.game;
        let r = game.client.renderer.0.as_mut().ok_or("no renderer")?;
        match request {
            CaptureRequest::Keeping => {}
            CaptureRequest::On => {
                if !r.keeps_capture_copies() {
                    r.keep_capture_copies(true);
                    // The copies start empty: mesh every section again.
                    game.all_sections_changed();
                }
            }
            CaptureRequest::Off => r.keep_capture_copies(false),
            CaptureRequest::Write { .. } => {
                return Err("render-capture writes through write_render_capture".into());
            }
        }
        let r = game.client.renderer.0.as_ref().ok_or("no renderer")?;
        Ok(CaptureKeeping {
            ok: true,
            keeping: r.keeps_capture_copies(),
        })
    }

    /// Writes the scene to `dir`; `reply` gets the written files.
    pub(in crate::game) fn write_render_capture(
        &mut self,
        dir: std::path::PathBuf,
        reply: &Sender<String>,
    ) -> Result<()> {
        let game = &mut *self.game;
        if game.client.pending_render_capture.0.is_some() {
            return Err("a render capture is already pending".into());
        }
        let settings = game.render_capture_settings();
        let r = game.client.renderer.0.as_mut().ok_or("no renderer")?;
        if !r.keeps_capture_copies() {
            return Err("no mesh copies kept: run render-capture on (or start with \
                SUNRISE_RENDER_CAPTURE=1) and let the terrain settle first"
                .into());
        }
        r.capture = Some(sunrise_client::gfx::capture::Request { dir, settings });
        game.client.pending_render_capture.0 = Some(reply.clone());
        Ok(())
    }

    /// Holds simulation and player packets at a control-fixture barrier, or lets them go.
    pub(in crate::game) fn server_hold(&mut self, held: bool) -> Result<Done> {
        let game = &mut *self.game;
        game.require_world()?;
        if let Some(server) = &game.client.integrated {
            server
                .ask(|done| OwnerRequest::Control(ControlRequest::HoldServer { held, done }))
                .ok_or(NO_ANSWER)?;
        } else if game.client.remote.is_some() {
            return Err("server-hold requires the world's host".into());
        } else {
            game.client.hold_server = held;
        }
        Ok(Done::OK)
    }

    /// Stalls the window thread for `millis` (at most 5000).
    pub(in crate::game) fn stall(&mut self, millis: u64) -> Result<Done> {
        if millis > 5000 {
            return Err("stall is limited to 5000 milliseconds".into());
        }
        std::thread::sleep(Duration::from_millis(millis));
        Ok(Done::OK)
    }

    pub(in crate::game) fn sculk(&mut self, request: &SculkRequest) -> Result<Sculk> {
        let server = self
            .game
            .client
            .integrated
            .as_ref()
            .ok_or("sculk requires a single-player world")?;
        let words = request.words();
        let value = server
            .ask(|reply| OwnerRequest::Control(ControlRequest::Sculk { words, reply }))
            .ok_or(NO_ANSWER)??;
        Ok(Sculk(value))
    }

    /// Damages the dragon's head as the player would.
    pub(in crate::game) fn dragon_hurt(&mut self, amount: f32) -> Result<Done> {
        let server = self
            .game
            .client
            .integrated
            .as_ref()
            .ok_or("dragon-hurt requires a single-player world")?;
        server
            .ask(|reply| OwnerRequest::Control(ControlRequest::DragonHurt { amount, reply }))
            .ok_or(NO_ANSWER)??;
        Ok(Done::OK)
    }

    /// Opens a villager trading menu with the world's trade sequences for `profession`.
    pub(in crate::game) fn trade(
        &mut self,
        profession: &str,
        level: i32,
        variant: Option<&str>,
    ) -> Result<Done> {
        let profession = profession.trim_start_matches("minecraft:");
        if !sunrise_sim::mobs::villager::profession_table()
            .entries()
            .iter()
            .any(|p| p.trade_set.as_deref() == Some(profession))
        {
            return Err(format!("unknown profession {profession}").into());
        }
        let variant = namespaced(variant.unwrap_or("plains"));
        self.game.open_preview_merchant(profession, &variant, level);
        Ok(Done::OK)
    }

    /// Opens the nearest horse's, donkey's or mule's inventory, taming or chesting it first.
    pub(in crate::game) fn mount_menu(&mut self, tame: bool, chest: bool) -> Result<Done> {
        let game = &mut *self.game;
        let eye = game.common.eye_position().ok_or("no player")?;
        let mobs = &game.common.entities.mobs;
        let index = (0..mobs.len())
            .filter(|&i| sunrise_sim::mobs::equine::is_equine(mobs[i].species()))
            .min_by(|&a, &b| {
                let d = |i: usize| {
                    let c = mobs[i].center();
                    (c[0] - eye[0]).powi(2) + (c[1] - eye[1]).powi(2) + (c[2] - eye[2]).powi(2)
                };
                d(a).total_cmp(&d(b))
            })
            .ok_or("no horse around")?;
        if tame {
            game.common.entities.mobs[index].extra.tame = true;
        }
        if chest {
            game.common.entities.mobs[index].extra.chested = true;
        }
        game.open_mount_menu(index);
        Ok(Done::OK)
    }

    pub(in crate::game) fn friends(
        &mut self,
        request: sunrise_sim::driver::FriendsRequest,
    ) -> Result<Report> {
        self.game.friends_request(request)
    }

    /// From the title screen: opens or creates the world in `saves/FOLDER`.
    pub(in crate::game) fn open_world(
        &mut self,
        folder: &str,
        seed: Option<i64>,
        creative: bool,
    ) -> Result<Done> {
        if self.game.client.title.0.is_none() {
            return Err("a world is already open".into());
        }
        self.game
            .open_world(folder, Some(folder), seed, creative, None)?;
        Ok(Done::OK)
    }

    /// From the title screen: joins `address` (offline mode) as `name` or the player.
    pub(in crate::game) fn connect(&mut self, address: &str, name: Option<&str>) -> Result<Done> {
        if self.game.client.title.0.is_none() {
            return Err("leave the current world first".into());
        }
        let name = name.map_or_else(|| self.game.common.options.player_name(), str::to_owned);
        self.game.connect_server(address, &name)?;
        Ok(Done::OK)
    }

    pub(in crate::game) fn disconnect(&mut self) -> Result<Done> {
        if self.game.client.remote.is_none() {
            return Err("not connected to a server".into());
        }
        self.game.leave_server(None)?;
        Ok(Done::OK)
    }

    pub(in crate::game) fn tp(&mut self, at: [f64; 3]) -> Result<Done> {
        let game = &mut *self.game;
        let to = Vec3::new(at[0], at[1], at[2]);
        let player = game.common.player.as_mut().ok_or("no player yet")?;
        player.position = to;
        player.velocity = Vec3::new(0.0, 0.0, 0.0);
        player.fall_distance = 0.0;
        game.common.previous_position = to;
        Ok(Done::OK)
    }

    pub(in crate::game) fn look(&mut self, yaw: f32, pitch: f32) -> Done {
        self.game.common.yaw = yaw;
        self.game.common.pitch = pitch.clamp(-90.0, 90.0);
        Done::OK
    }

    /// Sets the time of day, single player's on its server thread too.
    pub(in crate::game) fn time(&mut self, ticks: i64) -> Result<Done> {
        let game = &mut *self.game;
        game.common.world.day_time = ticks;
        if let Some(server) = &game.client.integrated {
            server
                .ask(|done| OwnerRequest::Control(ControlRequest::SetDayTime { time: ticks, done }))
                .ok_or(NO_ANSWER)?;
        }
        Ok(Done::OK)
    }

    /// Runs a command as the player would without the chat screen: a client command first,
    /// then single player's console on its server thread, or a joined server through chat.
    pub(in crate::game) fn command(&mut self, text: &str) -> Result<ChatReply> {
        use sunrise_gameplay_common::game::native_server::ClientCommandOutcome;
        let game = &mut *self.game;
        game.need_world()?;
        let text = text.trim();
        let text = text.strip_prefix('/').unwrap_or(text);
        if text.is_empty() {
            return Err("command TEXT".into());
        }
        let command = format!("/{text}");
        let remote = game.client.integrated.is_none() && game.client.remote.is_some();
        let client = if remote {
            game.send_signed_chat_input(&command)
        } else {
            game.run_client_native_command(text)
        };
        if let Some(client) = client {
            let outcome = match client {
                ClientCommandOutcome::Failed => None,
                ClientCommandOutcome::Success(result) => Some((true, result)),
            };
            return Ok(ChatReply(command_reply(
                game.client.chat_ui.chat.recent_lines(5),
                outcome,
            )));
        }
        // Single player's console is its server thread's.
        if let Some(server) = &game.client.integrated {
            let (chat, outcome) = server
                .ask(|reply| {
                    OwnerRequest::Control(ControlRequest::ConsoleCommand { command, reply })
                })
                .ok_or(NO_ANSWER)?;
            return Ok(ChatReply(command_reply(chat, outcome)));
        }
        // A server we joined answers in the chat, not to this reply: no `success`, no `result`.
        if remote {
            return Ok(ChatReply(json!({ "ok": true })));
        }
        Err("not connected to a world or server".into())
    }

    /// A chat line or `/command` as if typed into the chat screen.
    pub(in crate::game) fn chat(&mut self, text: &str) -> Result<ChatReply> {
        let game = &mut *self.game;
        let text = text.trim();
        if game.client.remote.is_some() {
            // As typed into the chat screen: history, then the client chat event.
            game.handle_chat_input(text);
            return Ok(ChatReply(json!({
                "ok": true,
                "chat": game
                    .remote_chat(5)
                    .unwrap_or_else(|| game.client.chat_ui.chat.recent_lines(5)),
            })));
        }
        // Client commands (NeoForge `ClientCommandHandler`) run on title and options
        // screens too, before any world opens.
        if let Some(command) = text.strip_prefix('/')
            && game.run_client_native_command(command).is_some()
        {
            return Ok(ChatReply(json!({
                "ok": true,
                "chat": game.client.chat_ui.chat.recent_lines(5),
            })));
        }
        game.require_world()?;
        // As if typed: a client mod's command runs before the line reaches the server, and the
        // Chat option's restrictions and the recent list apply to a connected server too.
        game.handle_chat_input(text);
        Ok(ChatReply(
            json!({ "ok": true, "chat": game.client.chat_ui.chat.recent_lines(5) }),
        ))
    }

    pub(in crate::game) fn chat_log(&self, lines: usize) -> ChatLog {
        ChatLog {
            chat: self
                .game
                .remote_chat(lines)
                .unwrap_or_else(|| self.game.client.chat_ui.chat.recent_lines(lines)),
        }
    }

    /// Presses, releases, taps or repeats the key named `name`, then lets the mods' mappings
    /// hear it and releases what a tap or an up let go, as the window's own key does.
    pub(in crate::game) fn key(
        &mut self,
        name: &str,
        action: KeyAction,
        event_loop: &dyn EventLoopCtl,
    ) -> Result<Done> {
        let key = key_code(name).ok_or_else(|| format!("unknown key {name}"))?;
        // The release must run whatever the press did: a lost one keeps Shift down.
        let pressed = self.game.key_press(key, name, action, event_loop);
        self.game.settle_title_mode();
        self.game.socket_key_input(key, action.word());
        if matches!(action, KeyAction::Tap | KeyAction::Up) {
            self.game.press_modifier_key(key, false);
        }
        pressed.map(|()| Done::OK)
    }

    /// Clicks at GUI pixel (x, y).
    pub(in crate::game) fn click_at(
        &mut self,
        x: f32,
        y: f32,
        right: bool,
        event_loop: &dyn EventLoopCtl,
    ) -> Result<ScreenReply> {
        let button = if right {
            MouseButton::Right
        } else {
            MouseButton::Left
        };
        self.game.synth_click(event_loop, x, y, button)?;
        Ok(self.screen())
    }

    pub(in crate::game) fn open_inventory(&mut self) -> Result<ScreenReply> {
        self.game.require_playing_screen()?;
        self.game.open_inventory();
        Ok(self.screen())
    }

    /// Opens the pause menu, as Escape does from the playing screen.
    pub(in crate::game) fn pause(&mut self) -> Result<ScreenReply> {
        self.game.require_playing_screen()?;
        self.game.key_pressed(KeyCode::Escape, KeyCode::Escape)?;
        Ok(self.screen())
    }

    fn screen(&self) -> ScreenReply {
        ScreenReply(json!({ "ok": true, "screen": self.game.screen_label() }))
    }

    pub(in crate::game) fn resume(&mut self) -> Done {
        if self.game.client.screen == Screen::Paused {
            self.game.set_screen(Screen::Playing);
        }
        Done::OK
    }

    /// The tick a wait of `ticks` ends on.
    pub(in crate::game) fn wait(&self, ticks: u64) -> Result<u64> {
        self.game.need_world()?;
        Ok(self.game.common.ticks + ticks)
    }

    pub(in crate::game) fn options(&mut self, page: Option<&str>) -> Result<Done> {
        let page = options_page(page.unwrap_or("main"))?;
        self.game.open_options_page(page);
        Ok(Done::OK)
    }

    /// Saves and quits.
    pub(in crate::game) fn quit(&mut self) -> Result<Done> {
        self.game.begin_closing_save(true)?;
        Ok(Done::OK)
    }
}

impl ClientGame<'_> {
    /// `key`'s press, release, tap or repeat, before the mods' mappings hear it.
    pub(in crate::game::client_side) fn key_press(
        &mut self,
        key: KeyCode,
        name: &str,
        action: KeyAction,
        event_loop: &dyn EventLoopCtl,
    ) -> Result<()> {
        if self.observed_screen_view().is_none()
            && !self.title_input_active()
            && !self.dialog_open()
            && !self.prompt_open()
        {
            self.require_world()?;
        }
        let up = action == KeyAction::Up;
        let tap = action == KeyAction::Tap;
        super::narrator::narrate_key(&mut self.client.narration, key, !up);
        // KeyboardHandler.keyPress: the debug keys see the physical key first.
        let physical = key;
        let repeat = action == KeyAction::Repeat;
        let menu_active = self.context_menu_key_active();
        let menu_modal = menu_active
            && (self.context_menu_open()
                || ((up || repeat) && self.context_menu_owns_key(Source::Agent, physical)));
        {
            use sunrise_client::debug_keys::KeyAction as DebugKey;
            if up {
                self.press_modifier_key(key, false);
                if !menu_active
                    || !self
                        .client
                        .screen_state
                        .0
                        .context_menu_input
                        .holds_other_source(Source::Agent, key)
                {
                    self.client.physical_keys.remove(&key);
                }
                if menu_modal {
                    self.debug_key_release_cleanup(key);
                } else {
                    self.debug_key(key, DebugKey::Release);
                }
            } else {
                self.press_modifier_key(key, true);
                self.client.physical_keys.insert(key);
                if !menu_modal && self.debug_key(key, DebugKey::Press) {
                    if tap {
                        self.press_modifier_key(key, false);
                        if !self
                            .client
                            .screen_state
                            .0
                            .context_menu_input
                            .holds_other_source(Source::Agent, key)
                        {
                            self.client.physical_keys.remove(&key);
                        }
                        self.debug_key(key, DebugKey::Release);
                    }
                    return Ok(());
                }
            }
        }
        if !up {
            if self.screenshot_shortcut(physical, repeat) {
                if tap {
                    self.finish_control_tap_release(physical);
                }
                return Ok(());
            }
            let letter = name.chars().next().filter(|_| name.len() == 1);
            let shortcut = self.edit_shortcut_for_letter(letter);
            if !self.dispatch_screen_key(
                event_loop,
                physical,
                true,
                repeat,
                shortcut,
                Source::Agent,
            )? && !self.key_press_canceled(physical, true, repeat)
            {
                self.native_panel_key_event(physical, true, repeat);
                self.mapped_key_event_from(physical, true, repeat, Source::Agent)?;
            }
        }
        if up || tap {
            if tap {
                self.settle_title_mode();
                self.finish_control_tap_release(physical);
            }
            if !self.dispatch_screen_key(event_loop, physical, false, false, None, Source::Agent)?
                && !self.key_press_canceled(physical, false, false)
            {
                self.native_panel_key_event(physical, false, false);
                self.mapped_key_event_from(physical, false, false, Source::Agent)?;
                self.release_control_keyboard_standin(physical);
            }
        }
        Ok(())
    }
}

/// A `minecraft:` id unless `name` names its namespace.
fn namespaced(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

/// The reply of `command` in a world you host or run alone: `ok` (the request
/// was delivered), its feedback lines and, from the command's result callbacks
/// (`recording_command_outcome`), `success` (any fork succeeded) and `result`
/// (the last fork's). None when no callback ran (a syntax error, an unknown
/// command, nothing served, a line refused before it ran): `success` is false
/// and `result` null.
fn command_reply(chat: Vec<String>, outcome: Option<(bool, i32)>) -> Value {
    let (success, result) = outcome.map_or((false, None), |(s, r)| (s, Some(r)));
    json!({ "ok": true, "chat": chat, "success": success, "result": result })
}

/// The key a step names: the game's own names (`key.keyboard.w`), a letter or digit, or one of
/// the short names (`space`, `shift`, `ctrl`, `esc`, `f3`, the arrows ...).
pub(in crate::game) fn key_code(name: &str) -> Option<KeyCode> {
    let name = name.to_ascii_lowercase();
    // The game's own names (`key.keyboard.w`), which a recording writes.
    if let Some(code) = sunrise_client::keybinds::key_code(&name) {
        return Some(code);
    }
    let letters = [
        KeyCode::KeyA,
        KeyCode::KeyB,
        KeyCode::KeyC,
        KeyCode::KeyD,
        KeyCode::KeyE,
        KeyCode::KeyF,
        KeyCode::KeyG,
        KeyCode::KeyH,
        KeyCode::KeyI,
        KeyCode::KeyJ,
        KeyCode::KeyK,
        KeyCode::KeyL,
        KeyCode::KeyM,
        KeyCode::KeyN,
        KeyCode::KeyO,
        KeyCode::KeyP,
        KeyCode::KeyQ,
        KeyCode::KeyR,
        KeyCode::KeyS,
        KeyCode::KeyT,
        KeyCode::KeyU,
        KeyCode::KeyV,
        KeyCode::KeyW,
        KeyCode::KeyX,
        KeyCode::KeyY,
        KeyCode::KeyZ,
    ];
    let digits = [
        KeyCode::Digit0,
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
    ];
    if let [c] = name.as_bytes() {
        return match c {
            b'a'..=b'z' => Some(letters[usize::from(c - b'a')]),
            b'0'..=b'9' => Some(digits[usize::from(c - b'0')]),
            _ => None,
        };
    }
    Some(match name.as_str() {
        "space" => KeyCode::Space,
        "shift" | "lshift" => KeyCode::ShiftLeft,
        "ctrl" | "control" | "lctrl" => KeyCode::ControlLeft,
        // The edit modifier on macOS (Cmd+A selects all there).
        "super" | "cmd" | "meta" => KeyCode::SuperLeft,
        "esc" | "escape" => KeyCode::Escape,
        "tab" => KeyCode::Tab,
        "enter" | "return" => KeyCode::Enter,
        "f1" => KeyCode::F1,
        "f2" => KeyCode::F2,
        "f3" => KeyCode::F3,
        "f4" => KeyCode::F4,
        "f5" => KeyCode::F5,
        "f6" => KeyCode::F6,
        "f11" => KeyCode::F11,
        "slash" | "/" => KeyCode::Slash,
        "backspace" => KeyCode::Backspace,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "left" => KeyCode::ArrowLeft,
        "right" => KeyCode::ArrowRight,
        "up" => KeyCode::ArrowUp,
        "down" => KeyCode::ArrowDown,
        _ => return None,
    })
}

impl ClientGame<'_> {
    pub(in crate::game::client_side) fn need_world(&self) -> Result<()> {
        if self.client.title.0.is_some() {
            return Err("no world open (title screen); use: open WORLD [SEED] [creative]".into());
        }
        Ok(())
    }

    pub(in crate::game::client_side) fn require_playing_screen(&self) -> Result<()> {
        if self.client.title.0.is_some() {
            return Err("no world open (title screen); use: open WORLD [SEED] [creative]".into());
        }
        if self.common.player.is_none() {
            return Err("the player has not spawned yet; try wait-ready".into());
        }
        if self.client.screen != Screen::Playing
            || self.client.book.is_some()
            || self.client.sign_edit.is_some()
        {
            return Err(format!(
                "the {} screen is open; close it first (close, or click-button)",
                self.screen_label()
            )
            .into());
        }
        Ok(())
    }

    /// The open screen's name in a step's reply.
    pub(in crate::game::client_side) fn screen_label(&self) -> &'static str {
        if self.dialog_open() {
            return "dialog";
        }
        if self.client.title.0.is_some() {
            return "title";
        }
        if self.client.book.is_some() {
            return "book";
        }
        if self.client.sign_edit.is_some() {
            return "sign";
        }
        match self.client.screen {
            Screen::Playing => "playing",
            Screen::GameModeSwitcher => "gamemode-switcher",
            Screen::Paused => "paused",
            Screen::Options => "options",
            Screen::Inventory if self.common.station.is_some() => "station",
            Screen::Inventory if self.common.container.is_some() => "container",
            Screen::Inventory => "inventory",
            Screen::Creative => "creative",
            Screen::Dead => "dead",
            Screen::Chat => "chat",
            Screen::Stats => "stats",
            Screen::Advancements => "advancements",
            Screen::WorldOptions => "world-options",
            Screen::Friends => "friends",
            Screen::Social => "social",
            Screen::ServerLinks => "server-links",
            Screen::ConfirmLink => "confirm-link",
            Screen::DemoIntro => "demo-intro",
            Screen::DialogWarning => "dialog-warning",
            Screen::CommandBlock => "command-block",
            Screen::BlockEditor => "block-editor",
            Screen::Win => "win",
            Screen::DebugOptions => "debug-options",
            Screen::Mod => "mod",
        }
    }

    /// The window events of a press and a release of `button` at GUI pixel (x, y), as the mouse
    /// makes them.
    pub(in crate::game::client_side) fn synth_click(
        &mut self,
        event_loop: &dyn EventLoopCtl,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> Result<()> {
        use super::input_origin::InputOrigin;
        use winit::event::{DeviceId, ElementState, WindowEvent};
        let id = self.client.window.0.as_ref().ok_or("no window yet")?.id();
        let projection = self
            .renderer_pointer_projection()
            .ok_or("no renderer yet")?;
        let device_id = DeviceId::dummy();
        let position = projection.window_pointer((x, y));
        self.handle_window_event(
            event_loop,
            id,
            WindowEvent::CursorMoved {
                device_id,
                position,
            },
            InputOrigin::Agent,
        );
        for state in [ElementState::Pressed, ElementState::Released] {
            self.handle_window_event(
                event_loop,
                id,
                WindowEvent::MouseInput {
                    device_id,
                    state,
                    button,
                },
                InputOrigin::Agent,
            );
        }
        Ok(())
    }

    /// Presses or releases `button` in the world, as the mouse does on the playing screen: the
    /// mods' pre and post hooks and mappings hear it, then the game's own mapping.
    pub fn mouse_button(&mut self, button: MouseButton, pressed: bool) -> Result<()> {
        self.require_world()?;
        if self.client.screen != Screen::Playing {
            return Err(
                format!("mouse needs the playing screen, not {}", self.screen_name()).into(),
            );
        }
        let input = sunrise_client::keybinds::mouse_name(button);
        let glfw_btn = crate::game::client_side::key_codes::glfw_button(button);
        let glfw_mods = crate::game::client_side::key_codes::glfw_modifiers(self.client.modifiers);
        let mut canceled = false;
        self.native_mouse_button_pre(glfw_btn, pressed, glfw_mods, &mut canceled);
        if !pressed {
            self.mod_mappings_button(button, false);
        }
        if canceled {
            return Ok(());
        }
        if pressed {
            self.mod_mappings_button(button, true);
        }
        self.mapped_mouse_event_from(button, &input, pressed, Source::Agent)?;
        self.native_mouse_button_post(glfw_btn, pressed, glfw_mods);
        Ok(())
    }
}
