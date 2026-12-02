//! The frame-time diagnostics the Driver's `bench`, `fly`, `stats` and `status` read
//! (game/runtime/driver.rs), and the input helpers the Driver's `key` shares with the window.
use super::Screen;
use super::event_loop::EventLoopCtl;
use serde_json::{Value, json};
use std::time::Instant;
use sunrise_client::gfx::pack_timing;
use sunrise_client::held::Source;
use sunrise_core::geometry::Vec3;
use sunrise_game_data::Result;
use sunrise_gameplay_common::game::owner_link::{ControlRequest, OwnerRequest};
use sunrise_sim::driver::GpuPassMode;
use winit::keyboard::KeyCode;

/// A straight camera path at constant speed, for repeatable benchmarks: the
/// player is placed on it every frame, facing along it.
pub struct Flight {
    pub(in crate::game) from: Vec3,
    pub(in crate::game) to: Vec3,
    pub(in crate::game) pitch: f32,
    pub(in crate::game) started: Instant,
    pub(in crate::game) seconds: f64,
    /// Reply with every frame time too (`fly ... PITCH raw`).
    pub(in crate::game) raw: bool,
    pub(in crate::game) upload_queue_work: [usize; 2],
    pub(in crate::game) mesh_uploads: [u64; 2],
    pub(in crate::game) reply: super::driver::Responder,
    /// The world's smoothed tick time each frame (the F3 server line): the
    /// server thread's when single player runs on one.
    pub(in crate::game) tick_ms: Vec<f32>,
}

impl Flight {
    pub(in crate::game::client_side) fn note_upload_queue_work(&mut self, work: [usize; 2]) {
        self.upload_queue_work = work;
    }

    pub(in crate::game::client_side) fn note_mesh_uploads(&mut self, count: usize, bytes: u64) {
        self.mesh_uploads[0] += count as u64;
        self.mesh_uploads[1] += bytes;
    }
}

impl crate::game::ClientGame<'_> {
    pub(in crate::game::client_side) fn record_streaming_work(
        &mut self,
        rendered: bool,
        block_entity_work: [u64; 2],
        spans: &[sunrise_level::spans::Span],
    ) {
        if let Some(flight) = self.client.flight.0.as_mut().filter(|flight| flight.raw) {
            let visited = self
                .common
                .world
                .block_entities
                .take_column_unload_entries();
            let [sorted, merged] = std::mem::take(&mut flight.upload_queue_work);
            let mesh_uploads = std::mem::take(&mut flight.mesh_uploads);
            if rendered {
                self.client.frame_stats.record_streaming_work(
                    visited,
                    sorted,
                    merged,
                    mesh_uploads,
                    block_entity_work,
                    spans,
                );
            }
        }
    }

    /// Move the camera along the running flight; reply when it ends.
    pub(in crate::game::client_side) fn advance_flight(&mut self) {
        let tick_ms = self
            .client
            .integrated
            .as_ref()
            .map_or(0.0, |s| s.smoothed_tick_ms());
        let Some(flight) = self.client.flight.0.as_mut() else {
            return;
        };
        flight.tick_ms.push(tick_ms);
        let flight = &*flight;
        let t = (flight.started.elapsed().as_secs_f64() / flight.seconds).min(1.0);
        let (a, b) = (flight.from, flight.to);
        let d = [b.x - a.x, b.y - a.y, b.z - a.z];
        let at = Vec3::new(a.x + d[0] * t, a.y + d[1] * t, a.z + d[2] * t);
        // Minecraft yaw: 0 faces +Z, 90 faces -X.
        self.common.yaw = (-d[0]).atan2(d[2]).to_degrees() as f32;
        self.common.pitch = flight.pitch;
        if let Some(player) = self.common.player.as_mut() {
            player.position = at;
            player.velocity = Vec3::new(0.0, 0.0, 0.0);
            player.fall_distance = 0.0;
            // Stay where the flight ends (creative flight).
            player.flying = true;
            self.common.previous_position = at;
        }
        if t >= 1.0
            && let Some(flight) = self.client.flight.0.take()
        {
            let mut summary = self.client.frame_stats.summary();
            self.add_async_occlusion_stats(&mut summary);
            let n = flight.tick_ms.len().max(1) as f32;
            summary["tick_ms"] = (flight.tick_ms.iter().sum::<f32>() / n).into();
            summary["tick_ms_max"] = flight.tick_ms.iter().copied().fold(0.0, f32::max).into();
            if flight.raw {
                self.add_raw_series(&mut summary);
                self.client.frame_stats.add_flight_series(&mut summary);
            }
            flight.reply.frames(summary);
        }
    }
    /// The game's settings a render capture records beside the renderer's own state.
    pub(in crate::game::client_side) fn render_capture_settings(
        &self,
    ) -> sunrise_client::gfx::capture::Settings {
        let s = &self.client.settings;
        sunrise_client::gfx::capture::Settings {
            graphics_api: format!("{:?}", s.sunrise.api),
            translucent_batching: s.sunrise.translucent_batching,
            texture_filtering: s.file.int("textureFiltering"),
            anisotropy_bit: s.file.int("maxAnisotropyBit"),
            mipmap_levels: s.mipmap_levels.max(0) as u32,
            resolution_scale: s.sunrise.resolution_scale as f32 / 100.0,
            fxaa: s.sunrise.fxaa,
            taa: s.sunrise.taa,
            upscale: s.sunrise.upscaling.ratio(),
            render_distance: self.client.streaming.radius,
            resources: self.common.options.resources.clone(),
            atlas: sunrise_client::gfx::capture::AtlasCheck::of(&self.client.client_pack.render),
        }
    }
    /// The frame summary, with Sunrise's own passes' median GPU times while they are timed.
    pub(in crate::game::client_side) fn summary_with_passes(&self) -> Value {
        let mut summary = self.client.frame_stats.summary();
        let passes = self
            .client
            .renderer
            .0
            .as_ref()
            .map(|r| r.own_pass_times())
            .unwrap_or_default();
        if !passes.is_empty() {
            summary["gpu_passes"] = Value::Object(
                passes
                    .into_iter()
                    .map(|(name, ms)| (name, json!(ms)))
                    .collect(),
            );
        }
        if let Some(r) = self.client.renderer.0.as_ref().filter(|r| r.pass_detail())
            && let Some(support) = r.pass_detail_support()
            && let Value::Object(detail) =
                pack_timing::detail_json(&r.own_pass_parts(), &r.own_pass_counters(), support)
            && let Some(summary) = summary.as_object_mut()
        {
            summary.extend(detail);
        }
        self.add_async_occlusion_stats(&mut summary);
        summary
    }

    pub(in crate::game::client_side) fn add_async_occlusion_stats(&self, summary: &mut Value) {
        if let Some(culler) = &self.client.occlusion.0.async_culler {
            summary["async_occlusion_culling"] = culler.stats_value();
        }
    }

    /// Adds the allocations since the last rendered frame to the frame stats; the first frame has no mark.
    pub(in crate::game::client_side) fn record_frame_allocs(&mut self) {
        use sunrise_threads::alloc_count::{here, process};
        let now = (here(), process());
        if let Some((window, all)) = self.client.alloc_mark.replace(now) {
            self.client.frame_stats.record_allocs(
                now.0.since(window),
                now.1.since(all),
                Instant::now(),
            );
        }
    }
    /// Every frame's times, and its allocations in builds that count (`raw`).
    pub(in crate::game::client_side) fn add_raw_series(&self, summary: &mut Value) {
        self.client.frame_stats.add_series(summary);
        if sunrise_threads::alloc_count::ON {
            summary["alloc_count"] = self.client.frame_stats.alloc_counts().into();
            summary["alloc_bytes"] = self.client.frame_stats.alloc_bytes().into();
        }
    }
    pub(in crate::game::client_side) fn reset_frame_stats(&mut self) {
        self.client.frame_stats.reset();
        if let Some(culler) = &self.client.occlusion.0.async_culler {
            culler.reset_stats();
        }
    }
    /// Once a frame: answers a bench that ended, ends the frame's widgets, narrates the
    /// screen, and runs the profiler's and the Driver's work.
    pub(in crate::game::client_side) fn poll_control(&mut self, event_loop: &dyn EventLoopCtl) {
        if let Some((deadline, reply, raw)) = self.client.pending_bench.0.take() {
            if Instant::now() >= deadline {
                let mut summary = self.summary_with_passes();
                if raw {
                    self.add_raw_series(&mut summary);
                }
                reply.frames(summary);
            } else {
                self.client.pending_bench.0 = Some((deadline, reply, raw));
            }
        }
        sunrise_client::widgets::end_frame(self.client.frames);
        self.narrate_screen();
        self.poll_profile();
        self.poll_driver(event_loop);
    }

    /// Characters the open screen's focused text box takes: a key press's surviving
    /// characters (`charTyped`).
    /// Nothing here is a key — the caller drops control characters. `Err` when
    /// no text box of the screen takes them.
    pub fn type_chars_into_screen(&mut self, text: &str) -> Result<()> {
        if self.client.screen_state.0.widgets.has_focus() {
            return Err("focused mounted widget declined character input".into());
        }
        if self.dialog_open() && self.dialog_type(text) {
            return Ok(());
        }
        if self.prompt_open() {
            return Err("no focused editor accepted character input".into());
        }
        if self.client.book.is_some() {
            if matches!(
                self.client.book,
                Some(super::books::BookScreen::Edit { .. })
            ) {
                self.book_type(text);
                return Ok(());
            }
            return Err("the open book is not editable".into());
        }
        if self.client.sign_edit.is_some() {
            self.sign_input(None, Some(text));
            return Ok(());
        }
        // The title's screens: the world name, the seed, a server's address.
        // A screen opened over the title (Options, say) keeps its own text.
        if self.preset_editor_title().is_some() {
            return if self.preset_editor_type_text(text) {
                Ok(())
            } else {
                Err("preset editor did not consume character".into())
            };
        }
        if title_owns_text(&self.client.screen, self.client.title.0.is_some()) {
            if self.vanilla_text_field_focused() {
                self.title_edit(Some(text), false);
                return Ok(());
            }
            return Err("the title screen has no focused editor".into());
        }
        let screen = self.client.screen;
        match screen {
            Screen::Chat => self.chat_type(text),
            Screen::CommandBlock => self.command_block_type(text),
            Screen::Social => self.social_type(text),
            Screen::BlockEditor if self.vanilla_text_field_focused() => {
                self.block_editor_type(text)
            }
            Screen::DebugOptions if self.vanilla_text_field_focused() => {
                self.debug_options_type(text)
            }
            Screen::Options
                if self.client.chat_ui.options.typing() && !self.options_waiting_for_key() =>
            {
                self.client
                    .chat_ui
                    .options
                    .type_text(&self.client.gui.atlas, text)
            }
            // The port, or the game rules' search and number boxes.
            Screen::WorldOptions if self.world_options_typing() => {
                self.world_options_text(Some(text))
            }
            Screen::Inventory | Screen::Creative if self.mod_browser_typing() => {
                self.mod_browser_text(Some(text), false)
            }
            Screen::Inventory if self.recipe_search_focused() => {
                self.recipe_text(Some(text), false)
            }
            // The anvil's rename box, while it has an input to name.
            Screen::Inventory if self.station_typing() => self.station_text(Some(text), false),
            Screen::Creative if self.client.creative_screen.0.tab().search => {
                // CreativeModeInventoryScreen.charTyped: the chat key that
                // opened the tab does not type its letter.
                if std::mem::take(&mut self.client.creative_ignore_text) {
                    return Ok(());
                }
                // As typed: replaces a selected query, keeps the length limit.
                self.creative_search_edit(Some(text))
            }
            _ => {
                return Err(
                    "type needs the chat screen (key t tap), a sign or book, the language search, the creative search, the anvil or World Options".into(),
                );
            }
        }
        Ok(())
    }

    pub(in crate::game::client_side) fn require_world(&self) -> Result<()> {
        if self.client.title.0.is_some() {
            return Err("no world open; use: open WORLD [SEED] [creative]".into());
        }
        Ok(())
    }

    /// Release modifier, physical-key and debug-key state for the up half of a socket `key … tap`.
    #[inline(always)]
    pub(in crate::game) fn finish_control_tap_release(&mut self, physical: KeyCode) {
        self.press_modifier_key(physical, false);
        let tap_menu = self.context_menu_key_active();
        if !tap_menu
            || !self
                .client
                .screen_state
                .0
                .context_menu_input
                .holds_other_source(Source::Agent, physical)
        {
            self.client.physical_keys.remove(&physical);
        }
        if tap_menu
            && (self.context_menu_open() || self.context_menu_owns_key(Source::Agent, physical))
        {
            self.debug_key_release_cleanup(physical);
        } else {
            self.debug_key(physical, sunrise_client::debug_keys::KeyAction::Release);
        }
    }

    /// Release any untagged keyboard-standin holds on non-toggle keys bound to `physical`.
    pub(in crate::game::client_side) fn release_control_keyboard_standin(
        &mut self,
        physical: KeyCode,
    ) {
        for key in self
            .client
            .settings
            .keys
            .translate_all(physical)
            .into_iter()
            .flatten()
        {
            self.client.physical_keys.remove(&key);
            if !matches!(key, KeyCode::ShiftLeft | KeyCode::ControlLeft)
                && self.client.keys.held_by(&key, Source::Keyboard)
            {
                self.release_device_key(&key, Source::Keyboard);
            }
        }
    }

    pub(in crate::game::client_side) fn screen_name(&self) -> &'static str {
        if self.client.screen == Screen::Win {
            return "win";
        }
        if self.client.title.0.is_some() {
            return "title";
        }
        match self.client.screen {
            Screen::Playing => "playing",
            Screen::GameModeSwitcher => "gamemode-switcher",
            Screen::Paused => "paused",
            Screen::Options => "options",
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

    pub(in crate::game::client_side) fn control_status(&self) -> Value {
        let player = self.common.player.as_ref().map(|p| {
            json!({
                "position": [p.position.x, p.position.y, p.position.z],
                "velocity": [p.velocity.x, p.velocity.y, p.velocity.z],
                "on_ground": p.ground.on_ground,
                // Abilities.flying, which the harnesses toggle and check before a flight.
                "flying": p.flying,
                "health": p.health.health(),
                // The maximum the HUD's hearts last read (its cached value).
                "max_health": p
                    .attributes
                    .lookup(p.attributes.key("minecraft:max_health").as_ref())
                    .and_then(|h| p.attributes.instance(&h).ok())
                    .map(|i| i.cached_value()),
                "food": p.health.food.food,
            })
        });
        let target = self.pick().map(|hit| {
            let state = self.common.world.block(hit.pos[0], hit.pos[1], hit.pos[2]);
            json!({ "pos": hit.pos, "block": &*self.res.facts().get(state).name })
        });
        let renderer = self.client.renderer.0.as_ref().map(|r| {
            let [arena_bytes, section_vertex_bytes] = r.section_vertex_bytes();
            // Device memory by the backend's allocator (Vulkan; absent elsewhere).
            let memory = r.device.generate_allocator_report();
            json!({
                "gpu": r.info.name,
                "vendor": vendor_name(r.info.vendor),
                "driver": format!("{} {}", r.info.driver, r.info.driver_info).trim(),
                "device_type": match r.info.device_type {
                    wgpu::DeviceType::IntegratedGpu => "integrated",
                    wgpu::DeviceType::DiscreteGpu => "discrete",
                    wgpu::DeviceType::VirtualGpu => "virtual",
                    wgpu::DeviceType::Cpu => "cpu",
                    wgpu::DeviceType::Other => "other",
                },
                "backend": format!("{:?}", r.info.backend),
                "size": [r.config.width, r.config.height],
                "present_mode": format!("{:?}", r.config.present_mode),
                "drawn_sections": r.drawn_sections,
                "section_draws": r.section_draws,
                "section_draw_calls": r.section_draw_calls,
                "culled_sections": r.culled_sections(),
                "gpu_culling": r.gpu_culling(),
                "gpu_culling_mode": self.client.settings.sunrise.gpu_culling.name(),
                "gpu_culling_auto": self.client.gpu_culling_auto.state(),
                // The world's resolution scale in percent, Dynamic Resolution's where it is on.
                "resolution_scale": super::frame_autotune::world_scale(
                    &self.client.settings.sunrise,
                    &self.client.dynamic_resolution
                ),
                "dynamic_resolution": self.client.settings.sunrise.dynamic_resolution,
                "gpu_frame": r.gpu_frame(),
                "gpu_fading": r.gpu_fading(),
                "gpu_culling_offer": format!("{:?}", r.gpu_culling_offer()),
                "gpu_occluding": r.gpu_occluding(),
                "stats_lag": r.stats_lag(),
                "uploaded_bytes": r.uploaded_bytes,
                "resident_sections": r.resident_sections(),
                "arena_bytes": arena_bytes,
                "section_vertex_bytes": section_vertex_bytes,
                "packed_layout": r.packed_layout(),
                "gpu_allocated_bytes": memory.as_ref().map(|m| m.total_allocated_bytes),
                "gpu_reserved_bytes": memory.as_ref().map(|m| m.total_reserved_bytes),
            })
        });
        // The keyboard as the OS reports it (screens read Shift and Ctrl here).
        let mut physical_keys: Vec<_> = self
            .client
            .physical_keys
            .iter()
            .map(|k| format!("{k:?}"))
            .collect();
        physical_keys.sort();
        // The other players' cracks this client draws (LevelRenderer.destroyingBlocks).
        let destroying: Vec<_> = self
            .client
            .destroying
            .iter()
            .map(|(id, crack)| json!({ "id": id, "pos": crack.pos, "stage": crack.stage }))
            .collect();
        let mut status = json!({
            "screen": self.screen_name(),
            "debug": {
                "overlay": self.client.debug,
                "hitboxes": self.debug_entry("entity_hitboxes"),
                "chunk_borders": self.debug_entry("chunk_borders"),
                "pause_menu": self.client.pause_menu,
                "advanced_tooltips": self.client.settings.file.bool("advancedItemTooltips"),
                "pause_on_lost_focus": self.client.settings.file.bool("pauseOnLostFocus"),
                "clipboard": self.client.clipboard.0.copied(),
            },
            "dimension": self.dim.id(),
            "creative": self.creative,
            "player": player,
            "yaw": self.yaw,
            "pitch": self.pitch,
            "target": target,
            "selected": self.selected + 1,
            "held": self.held().map(|s| json!({ "item": &*s.item, "count": s.count })),
            "offhand": self.offhand.as_ref().map(|s| json!({ "item": &*s.item, "count": s.count, "damage": s.damage })),
            "keys": self.client.keys.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>(),
            // The keyboard as the OS reports it (Shift and Ctrl in screens).
            "fps": self.client.fps,
            "frames": self.client.frames,
            "ticks": self.ticks,
            "day_time": self.world.day_time,
            "music": self.client.music.current(&self.client.audio.0.engine),
            "sounds": self.client.audio.0.census(),
            "tridents": self.entities.tridents.len(),
            "rockets": self.entities.rockets.len(),
            // A client of a server (single player's server thread) knows the
            // carts it was sent.
            "carts": self.remote_carts().unwrap_or_else(|| self.entities.carts.iter().map(|c| serde_json::json!({"kind": c.kind.id(), "position": [c.core.position.x, c.core.position.y, c.core.position.z], "velocity": [c.core.velocity.x, c.core.velocity.y, c.core.velocity.z]})).collect::<Vec<_>>()),
            "riding": self.riding,
            "using": self.using,
            "render_distance": self.client.streaming.radius,
            "chunks": self.world.chunks.len(),
            "mobs": self.entities.mobs.len(),
            "block_entities": self.world.block_entities.len(),
            "pending_chunks": self.client.streaming.pending() + self.client.pending_uploads.0.len() + self.remote_backlog(),
            "generated_chunks": self.client.streaming.generated_total,
            "meshed_sections": self.client.streaming.meshed_total,
            "streaming": self.client.streaming.stages().into_iter().map(|(k, v)| (k.to_string(), v.into())).collect::<serde_json::Map<_, _>>(),
            "dirty_light": self.world.dirty_light.len(),
            "renderer": renderer,
            "display": self.client.window.0.as_deref().and_then(sunrise_client::monitor::of).map(|m| json!({
                "width": m.size().width,
                "height": m.size().height,
                "scale": m.scale_factor(),
                "refresh_hz": m.refresh_rate_millihertz().map(|r| r.div_ceil(1000)),
            })),
            "uptime_seconds": self.client.started.elapsed().as_secs_f64(),
            "server": self.remote_status(),
            // The names the name tags show now, seen from the eyes.
            "name_tags": self
                .eye_position()
                .map(|e| self.shown_name_tags(glam::DVec3::from_array(e))),
        });
        let (fishing, fight) = self
            .client
            .integrated
            .as_ref()
            .and_then(|server| {
                server.ask(|reply| OwnerRequest::Control(ControlRequest::StatusExtras(reply)))
            })
            .and_then(std::result::Result::ok)
            .unwrap_or_else(|| {
                (
                    self.common.hook_status(),
                    json!({
                        "dragon": self.entities.dragon.as_ref().map(|d| json!({
                            "id": d.id,
                            "position": [d.position.x, d.position.y, d.position.z],
                            "health": d.health,
                            "phase": d.phase.id(),
                            "death_time": d.death_time,
                            "strafing": Value::Null,
                        })),
                        "players": 0,
                        "crystals": self.entities.crystals.len(),
                        "crystal_list": self.entities.crystals.iter().map(|c| json!({
                            "id": c.id,
                            "position": [c.position.x, c.position.y, c.position.z],
                        })).collect::<Vec<_>>(),
                        "alive_crystals": self.entities.crystals.len(),
                        "killed": false,
                        "exit_portal": Value::Null,
                        "respawn": Value::Null,
                    }),
                )
            });
        status["fishing"] = json!(fishing);
        status["fight"] = fight;
        // Parallel Tick: the setting, whether the next tick shares its work, and Auto's state.
        let (setting, on, auto) = sunrise_sim::parallel::status();
        status["parallel_tick"] = json!({ "setting": setting, "on": on, "auto": auto });
        status["pending_uploads"] = self.client.pending_uploads.0.len().into();
        status["destroying"] = json!(destroying);
        status["physical_keys"] = json!(physical_keys);
        status["heard"] = json!(self.client.audio.0.heard);
        status["stopped_sounds"] = json!(self.client.audio.0.stopped);
        // Boats, minecarts, armor stands, item frames and paintings.
        status["objects"] = json!(self.objects_status());
        status["lightning"] = json!({"bolts": self.entities.bolts.len(), "struck": self.client.lightning_seen[0],
            "flashes": self.client.lightning_seen[1], "flash": self.flash});
        // Primed TNT, falling blocks, projectiles, tridents and end crystals.
        status["projectiles"] = json!(self.client_projectiles_status());
        let mut fangs_vertices = Vec::new();
        self.fangs_geometry(glam::DVec3::ZERO, 0.5, &mut fangs_vertices);
        status["fangs_vertices"] = json!(fangs_vertices.len());
        status["maps"] = json!(self.maps_status());
        // The particles made so far, by type.
        status["particles"] = json!(self.client.particles.0.made());
        // The pickup particles made so far, by what was taken.
        status["pickups"] = json!(self.client.pickups.0.made());
        // The world border this side knows of.
        status["border"] = json!({ "center": self.border.center(), "size": self.border.size() });
        // The scoreboard sidebar the HUD shows.
        status["sidebar"] = self.sidebar_status();
        status
    }
}

/// PCI vendor IDs of the GPU makers players have (Apple's is wgpu's Metal value).
pub(in crate::game) fn vendor_name(id: u32) -> String {
    match id {
        0x10de => "nvidia".into(),
        0x1002 | 0x1022 => "amd".into(),
        0x8086 => "intel".into(),
        0x106b => "apple".into(),
        0x5143 => "qualcomm".into(),
        0x13b5 => "arm".into(),
        0x10005 => "mesa".into(),
        0 => String::new(),
        other => format!("{other:#06x}"),
    }
}

/// The (times, detail) switches a `gpu-passes` mode leaves, given the current ones.
pub(in crate::game) fn gpu_pass_switches(
    mode: Option<GpuPassMode>,
    now: (bool, bool),
) -> (bool, bool) {
    match mode {
        None => now,
        Some(GpuPassMode::On) => (true, false),
        Some(GpuPassMode::Detail) => (true, true),
        Some(GpuPassMode::Off) => (false, false),
    }
}

/// The `gpu-passes` reply: the switches and what detail can show on this device.
pub(in crate::game) fn gpu_passes_reply(
    passes: bool,
    detail: bool,
    support: Option<pack_timing::DetailSupport>,
) -> Value {
    let shown = support.map(pack_timing::support_json);
    let field = |key: &str, none: Value| shown.as_ref().map_or(none, |s| s[key].clone());
    json!({
        "ok": true,
        "gpu_passes": passes,
        "detail": detail,
        "parts_mode": field("parts_mode", Value::Null),
        "counters": field("counters", json!(false)),
        "fragment_unit": field("fragment_unit", Value::Null),
    })
}

/// The title's own screens (not one opened over it, as Options is) take the
/// text: the world name, the seed, a server's address.
pub(in crate::game::client_side) fn title_owns_text(screen: &Screen, title_up: bool) -> bool {
    title_up && *screen == Screen::Playing
}

use sunrise_gameplay_common::game::pick_ray::PickRayGameExt1 as _;

#[cfg(test)]
pub(in crate::game) mod tests {
    use super::*;

    #[test]
    fn the_title_takes_text_only_on_its_own_screens() {
        assert!(title_owns_text(&Screen::Playing, true));
        assert!(!title_owns_text(&Screen::Playing, false));
        assert!(!title_owns_text(&Screen::Options, true));
        assert!(!title_owns_text(&Screen::Chat, true));
    }

    #[test]
    fn gpu_passes_detail_replies_detail_and_on_turns_it_off_again() {
        let support = pack_timing::DetailSupport {
            parts: pack_timing::PartsMode::SeparatePasses,
            encoder_stamps: false,
            counters: true,
            fragment_unit: Some(pack_timing::FragmentUnit::Quad),
        };
        let (passes, detail) = gpu_pass_switches(Some(GpuPassMode::Detail), (false, false));
        let reply = gpu_passes_reply(passes, detail, Some(support));
        assert_eq!(reply["detail"], true);
        assert_eq!(reply["gpu_passes"], true);
        assert_eq!(reply["parts_mode"], "separate_passes");
        assert_eq!(reply["counters"], true);
        assert_eq!(reply["fragment_unit"], "quad");
        let (passes, detail) = gpu_pass_switches(Some(GpuPassMode::On), (passes, detail));
        let reply = gpu_passes_reply(passes, detail, None);
        assert_eq!(
            (reply["gpu_passes"].as_bool(), reply["detail"].as_bool()),
            (Some(true), Some(false))
        );
        assert_eq!(
            (reply["parts_mode"].is_null(), reply["counters"].as_bool()),
            (true, Some(false))
        );
        assert_eq!(
            gpu_pass_switches(Some(GpuPassMode::Off), (true, true)),
            (false, false)
        );
        assert_eq!(gpu_pass_switches(None, (true, true)), (true, true));
    }

    #[test]
    fn a_benchmark_profile_only_goes_with_a_benchmark() {
        let parse = |args: &[&str]| {
            super::super::Options::parse(args.iter().map(|a| a.to_string())).map(|o| o.unwrap())
        };
        assert!(
            parse(&["--benchmark", "village", "--profile"])
                .unwrap()
                .benchmark_profile
        );
        assert!(
            !parse(&["--benchmark", "village"])
                .unwrap()
                .benchmark_profile
        );
        assert!(parse(&["--profile"]).is_err());
    }

    #[test]
    fn a_benchmark_set_only_goes_with_the_trip() {
        let parse = |args: &[&str]| {
            super::super::Options::parse(args.iter().map(|a| a.to_string())).map(|o| o.unwrap())
        };
        let set = parse(&["--benchmark", "travel", "--benchmark-set", "gpu-culling=on"]).unwrap();
        assert_eq!(set.benchmark_set, Some(("gpu-culling".into(), "on".into())));
        let before = parse(&["--benchmark-set", "gpu-culling=on", "--benchmark", "travel"]);
        assert!(before.is_ok());
        for args in [
            &[
                "--benchmark",
                "standard",
                "--benchmark-set",
                "gpu-culling=on",
            ][..],
            &["--benchmark-set", "gpu-culling=on"],
            &[
                "--benchmark",
                "travel",
                "--benchmark-set",
                "gpu-culling=auto",
            ],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
