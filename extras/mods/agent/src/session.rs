//! The session: saved worlds and servers (what the Select World, Edit World and Multiplayer
//! screens do, by world folder), opening, joining and leaving, quitting, the options
//! (`options-get`, `options-set`, `options PAGE`, `render-distance`) and Open to LAN.
//!
//! Changing a world needs the title screen (no world open), as those screens do; deleting one
//! needs `--confirm`.
use crate::protocol::Handled;
use crate::server::{self, Pending, Where};
use mod_api::{
    ClientHost, ClientModifiers, CloudStatus, GameMode, KeyMappingId, KeyMappingInfo, NewWorldMode,
    OpenWorld, PublishError, PublishSettings, VanillaScreen,
};
use serde_json::{Map, Value, json};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "worlds                         the saved worlds, newest first: folder, name, mode, last played, version",
    "world-rename FOLDER NAME       rename a world (Edit World; its folder stays)",
    "world-backup FOLDER            zip a world into backups/ (Edit World > Make Backup)",
    "world-delete FOLDER --confirm  delete a world for good (Select World > Delete)",
    "servers                        the multiplayer server list (servers.dat): name and address",
    "open WORLD [SEED] [creative]   open or create a world from the title screen",
    "connect HOST[:PORT]            join a multiplayer server from the title screen",
    "disconnect                     leave the server for the server list",
    "quit                           save and exit",
    "options [PAGE]                 open an options screen (video sound controls keybinds chat accessibility language packs credits skin online)",
    "options-get [KEY...]           options.txt values by key, with their type, range or choices",
    "options-set KEY VALUE          set an option (enums by name, keys as key.keyboard.w), apply and save it",
    "render-distance N              chunks, 2..128",
    "lan open [PORT] [commands]     open the world to the network (PORT 0 picks one)",
    "lan status                     the hosting state and the guests",
];

/// The largest render distance, as the engine's `MAX_RENDER_DISTANCE`.
const MAX_RENDER_DISTANCE: i32 = 128;

/// The text after the command word and `skip` more words: names and values with spaces.
fn rest_of(line_words: &[&str], skip: usize) -> String {
    line_words
        .get(1 + skip..)
        .map(|w| w.join(" "))
        .unwrap_or_default()
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let folder = || {
        words
            .get(1)
            .copied()
            .ok_or_else(|| format!("{} FOLDER: the folder from worlds", words[0]))
    };
    let on_title = |host: &dyn ClientHost| {
        if server::place(host) == Where::Title {
            Ok(())
        } else {
            Err(format!(
                "{} needs the title screen: save and leave the world first (pause, then Save and Quit to Title)",
                words[0]
            ))
        }
    };
    let value = match words[0] {
        "worlds" => {
            let worlds: Vec<Value> = host
                .saved_worlds()
                .iter()
                .map(|w| {
                    json!({
                        "folder": w.folder,
                        "name": w.name,
                        "mode": if w.mode == GameMode::Creative { "creative" } else { "survival" },
                        "last_played": w.last_played,
                        "commands": w.cheats,
                        "version": w.version,
                    })
                })
                .collect();
            json!({ "worlds": worlds })
        }
        "world-rename" => {
            on_title(host)?;
            let folder = folder()?;
            let name = rest_of(words, 1);
            if name.is_empty() {
                return Err("world-rename FOLDER NAME: missing the new name".into());
            }
            host.rename_world(folder, &name)
                .map_err(|e| e.to_string())?;
            json!({ "ok": true, "folder": folder, "name": name })
        }
        "world-delete" => {
            on_title(host)?;
            let folder = folder()?;
            if !words.contains(&"--confirm") {
                return Err(format!(
                    "world-delete deletes {folder} for good: ask the player, then add --confirm"
                ));
            }
            host.delete_world(folder).map_err(|e| e.to_string())?;
            json!({ "ok": true, "deleted": folder })
        }
        "world-backup" => {
            on_title(host)?;
            let folder = folder()?;
            let zip = host
                .backup_world(folder)
                .map_err(|e| format!("backup of {folder} failed: {e}"))?;
            let bytes = std::fs::metadata(&zip).map_or(0, |m| m.len());
            let backups = zip.parent().map(|p| p.display().to_string());
            json!({ "ok": true, "folder": folder, "backups": backups, "bytes": bytes })
        }
        "servers" => {
            let servers: Vec<Value> = host
                .saved_servers()
                .iter()
                .map(|s| json!({ "name": s.name, "address": s.address }))
                .collect();
            json!({ "servers": servers })
        }
        "open" => {
            if server::place(host) != Where::Title {
                return Err("a world is already open".into());
            }
            let folder = words
                .get(1)
                .copied()
                .ok_or_else(|| format!("missing argument 1 for {}", words[0]))?;
            let seed = match words.get(2) {
                Some(s) => Some(
                    s.parse::<i64>()
                        .map_err(|_| format!("invalid digit found in string: {s}"))?,
                ),
                None => None,
            };
            let creative = words.get(3) == Some(&"creative");
            let saved = host.saved_worlds().iter().any(|w| w.folder == folder);
            let world = if saved {
                OpenWorld::Folder(folder.to_owned())
            } else {
                OpenWorld::New {
                    name: folder.to_owned(),
                    seed,
                    mode: if creative {
                        NewWorldMode::Creative
                    } else {
                        NewWorldMode::Survival
                    },
                }
            };
            if !host.request_open_world(world) {
                return Err(format!(
                    "{folder} cannot be opened now: a world is already loading"
                ));
            }
            json!({ "ok": true })
        }
        "connect" => {
            if server::place(host) != Where::Title {
                return Err("leave the current world first".into());
            }
            let address = words
                .get(1)
                .copied()
                .ok_or_else(|| format!("missing argument 1 for {}", words[0]))?;
            if !host.request_join_server(address) {
                return Err(format!(
                    "{address} cannot be joined now: a world is already loading"
                ));
            }
            json!({ "ok": true })
        }
        "disconnect" => {
            // Leaves a server, or saves and leaves the single-player world, as the pause menu's
            // Disconnect does.
            host.disconnect(None)
                .map_err(|_| "not connected to a server".to_string())?;
            json!({ "ok": true })
        }
        "quit" => {
            if !host.request_client_quit() {
                return Err("the game is already quitting".into());
            }
            json!({ "ok": true })
        }
        "options" => {
            let screen = match words.get(1).copied().unwrap_or("main") {
                // `video` was Sunrise's graphics screen; vanilla's Video Settings is the one a mod
                // opens.
                "video" | "video-vanilla" => VanillaScreen::Video,
                "sound" => VanillaScreen::Sounds,
                "controls" => VanillaScreen::Controls,
                "keybinds" => VanillaScreen::KeyBinds,
                "chat" => VanillaScreen::Chat,
                "accessibility" => VanillaScreen::Accessibility,
                "language" => VanillaScreen::Language,
                "packs" => VanillaScreen::PackSelection,
                "credits" => VanillaScreen::CreditsAndAttribution,
                "skin" => VanillaScreen::SkinCustomization,
                "online" => VanillaScreen::Online,
                page @ ("main" | "mouse" | "font" | "mods" | "shader-packs" | "graphics"
                | "graphics-advanced" | "graphics-hdr" | "extras" | "sunrise" | "agent") => {
                    return Err(format!(
                        "options {page}: that screen is the engine's own; a mod opens only vanilla's options screens"
                    ));
                }
                other => return Err(format!("unknown options page {other}")),
            };
            host.open_screen(screen);
            json!({ "ok": true })
        }
        "render-distance" => {
            let word = words
                .get(1)
                .copied()
                .ok_or_else(|| format!("missing argument 1 for {}", words[0]))?;
            let n: i32 = word
                .parse()
                .map_err(|_| format!("invalid digit found in string: {word}"))?;
            if !(2..=MAX_RENDER_DISTANCE).contains(&n) {
                return Err(format!("render distance must be 2..{MAX_RENDER_DISTANCE}"));
            }
            let mut options = host.graphics_options();
            options.render_distance = n;
            host.set_graphics_options(options);
            json!({ "ok": true })
        }
        "options-get" => {
            let table = table();
            let keys = key_rows(host, words.len() == 1, &words[1..]);
            let wanted: Vec<String> = if words.len() > 1 {
                words[1..].iter().map(|w| (*w).to_owned()).collect()
            } else {
                table
                    .iter()
                    .map(|o| o.key.to_owned())
                    .chain(keys.iter().filter_map(key_option_name))
                    .collect()
            };
            let mut options = Map::new();
            for key in wanted {
                let described = describe(host, &table, &keys, &key)
                    .ok_or_else(|| format!("unknown option {key}; options-get lists them all"))?;
                options.insert(key, described);
            }
            json!({ "options": options })
        }
        "options-set" => {
            let key = words.get(1).copied().ok_or("options-set KEY VALUE")?;
            let value = rest_of(words, 1);
            if value.is_empty() {
                return Err("options-set KEY VALUE: missing the value".into());
            }
            let table = table();
            let keys = key_rows(host, false, &[key]);
            set(host, &table, &keys, key, &value)?;
            json!({ "ok": true, "key": key, "option": describe(host, &table, &keys, key) })
        }
        "lan" => return lan(host, words),
        _ => return Ok(Handled::No),
    };
    Ok(Handled::Reply(value))
}

/// `lan open [PORT] [commands] [force]` and `lan status`.
fn lan(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    match words.get(1).copied() {
        Some("open") => {
            if server::place(host) == Where::Title {
                return Err("open a world first".into());
            }
            let port = match words.get(2).filter(|w| w.parse::<u16>().is_ok()) {
                Some(p) => p.parse::<u16>().map_err(|e| e.to_string())?,
                None => 0,
            };
            let mut settings = PublishSettings::default();
            settings.cheats = words.contains(&"commands");
            settings.port = (port != 0).then_some(port);
            let port = host.publish_world(settings).map_err(|e| match e {
                PublishError::NotIntegrated => "no world of this game to open".to_string(),
                PublishError::AlreadyPublished => "the world is already open to LAN".to_string(),
                PublishError::Failed => "commands.publish.failed".to_string(),
                PublishError::Unavailable => {
                    "the integrated server stopped or did not answer within 10 s (the game log says which)"
                        .to_string()
                }
                other => format!("{other:?}"),
            })?;
            Ok(Handled::Reply(json!({ "ok": true, "port": port })))
        }
        Some("close") => Err(
            "lan close: vanilla has no unpublish, so the world stays open to LAN until it closes"
                .into(),
        ),
        Some("status") => {
            if server::place(host) != Where::Local {
                return Ok(Handled::Reply(json!({ "open": false })));
            }
            let reply = crate::events::current_reply()?;
            // However it was opened: the world options screen, `/publish` or `lan open`.
            let port = host.published_port();
            server::ask(
                host,
                "lan-status",
                Pending::Then(Box::new(move |_, result| {
                    let line = match result {
                        Ok(mut status) => {
                            if status["open"] == true && port.is_some() {
                                status["port"] = json!(port);
                            }
                            status.to_string()
                        }
                        Err(e) => crate::protocol::error_line(&e),
                    };
                    reply.send(line);
                })),
            )?;
            Ok(Handled::Deferred)
        }
        _ => Err("lan open|close|status|op".into()),
    }
}

// ---- the options --------------------------------------------------------------

const GRAPHICS_BACKEND: &[&str] = &["default", "opengl", "vulkan"];
const GRAPHICS_PRESET: &[&str] = &["fast", "fancy", "fabulous", "custom"];
const INACTIVITY: &[&str] = &["minimized", "afk"];
const CLOUDS: &[&str] = &["false", "fast", "true"];
const MAIN_HAND: &[&str] = &["left", "right"];
const PRESENCE: &[&str] = &["none", "limited", "all"];
const MUSIC_TOAST: &[&str] = &["never", "pause", "pause_and_toast"];
const MUSIC_FREQUENCY: &[&str] = &["DEFAULT", "FREQUENT", "CONSTANT"];

/// What an option accepts, as `options.txt`'s codecs do (the engine's option table).
#[derive(Clone, Copy, Debug)]
enum Spec {
    Bool,
    Int(i32, i32),
    LazyInt(i32),
    /// A slider of `min..=max` steps of `1 / k`.
    Scaled(i32, i32, f64),
    FrameLimit,
    Fov,
    WheelSensitivity,
    Unit,
    Named(&'static [&'static str]),
    Id(i32),
    Str,
}

/// An option's value between its text and its typed field.
#[derive(Clone, Debug, PartialEq)]
enum V {
    Bool(bool),
    Num(f64),
    Str(String),
}

/// `10^(value / 100)`, the mouse wheel sensitivity's log scale.
fn log_mouse(value: i32) -> f64 {
    10f64.powf(f64::from(value) / 100.0)
}

impl Spec {
    /// What it accepts, for `options-get` (the engine's `accepts`).
    fn accepts(self) -> Value {
        match self {
            Spec::Bool => json!({ "type": "bool" }),
            Spec::Int(lo, hi) => json!({ "type": "int", "min": lo, "max": hi }),
            Spec::LazyInt(lo) => json!({ "type": "int", "min": lo }),
            Spec::Scaled(imin, imax, k) => json!({
                "type": "double",
                "min": f64::from(imin) / k,
                "max": f64::from(imax) / k,
                "step": 1.0 / k,
            }),
            Spec::FrameLimit => json!({ "type": "int", "min": 10, "max": 260, "step": 10 }),
            Spec::Fov => json!({ "type": "int", "min": 30, "max": 110 }),
            Spec::WheelSensitivity => {
                json!({ "type": "double", "min": log_mouse(-200), "max": log_mouse(100) })
            }
            Spec::Unit => json!({ "type": "double", "min": 0.0, "max": 1.0 }),
            Spec::Named(names) => json!({ "type": "enum", "choices": names }),
            Spec::Id(count) => json!({ "type": "int", "min": 0, "max": count - 1 }),
            Spec::Str => json!({ "type": "string" }),
        }
    }

    /// The value as `options-get` shows it: enum values by name.
    fn show(self, value: &V) -> Value {
        match value {
            V::Bool(b) => (*b).into(),
            V::Str(s) => s.as_str().into(),
            V::Num(n) => match self {
                Spec::Named(names) => names
                    .get(*n as usize)
                    .map_or(Value::Null, |name| (*name).into()),
                Spec::Int(..) | Spec::LazyInt(_) | Spec::FrameLimit | Spec::Fov | Spec::Id(_) => {
                    (*n as i64).into()
                }
                Spec::Scaled(..) | Spec::WheelSensitivity | Spec::Unit | Spec::Bool | Spec::Str => {
                    (*n).into()
                }
            },
        }
    }

    /// A value from `options-set`'s text, or `None` when the option refuses it.
    fn parse(self, text: &str) -> Option<V> {
        let int = || text.parse::<i32>().ok();
        let double = || text.parse::<f64>().ok().filter(|v| !v.is_nan());
        match self {
            Spec::Bool => text.parse().ok().map(V::Bool),
            Spec::Int(lo, hi) => int()
                .filter(|v| (lo..=hi).contains(v))
                .map(|v| V::Num(v.into())),
            Spec::LazyInt(lo) => int().filter(|v| *v >= lo).map(|v| V::Num(v.into())),
            Spec::Scaled(imin, imax, k) => double()
                .filter(|v| (f64::from(imin) / k..=f64::from(imax) / k).contains(v))
                .map(V::Num),
            // `IntRange` steps of 10: 125 is 120.
            Spec::FrameLimit => int()
                .filter(|v| (10..=260).contains(v))
                .map(|v| V::Num(f64::from(v / 10 * 10))),
            Spec::Fov => int()
                .filter(|v| (30..=110).contains(v))
                .map(|v| V::Num(v.into())),
            Spec::WheelSensitivity => double()
                .filter(|v| (log_mouse(-200)..=log_mouse(100)).contains(v))
                .map(V::Num),
            Spec::Unit => double().filter(|v| (0.0..=1.0).contains(v)).map(V::Num),
            Spec::Named(names) => names
                .iter()
                .position(|n| *n == text)
                .map(|i| V::Num(i as f64)),
            Spec::Id(count) => int()
                .filter(|v| (0..count).contains(v))
                .map(|v| V::Num(v.into())),
            Spec::Str => Some(V::Str(text.to_owned())),
        }
    }
}

/// One `options.txt` key over its typed field.
struct Opt {
    key: &'static str,
    spec: Spec,
    get: fn(&dyn ClientHost) -> V,
    set: fn(&mut dyn ClientHost, V),
}

macro_rules! opt {
    ($key:literal, $spec:expr, $getter:ident, $setter:ident, $field:ident, bool) => {
        Opt {
            key: $key,
            spec: $spec,
            get: |h| V::Bool(h.$getter().$field),
            set: |h, v| {
                let mut o = h.$getter();
                if let V::Bool(b) = v {
                    o.$field = b;
                }
                h.$setter(o);
            },
        }
    };
    ($key:literal, $spec:expr, $getter:ident, $setter:ident, $field:ident, str) => {
        Opt {
            key: $key,
            spec: $spec,
            get: |h| V::Str(h.$getter().$field.clone()),
            set: |h, v| {
                let mut o = h.$getter();
                if let V::Str(s) = v {
                    o.$field = s;
                }
                h.$setter(o);
            },
        }
    };
    ($key:literal, $spec:expr, $getter:ident, $setter:ident, $field:ident, $t:ty) => {
        Opt {
            key: $key,
            spec: $spec,
            get: |h| V::Num(h.$getter().$field as f64),
            set: |h, v| {
                let mut o = h.$getter();
                if let V::Num(n) = v {
                    o.$field = n as $t;
                }
                h.$setter(o);
            },
        }
    };
}

macro_rules! input {
    ($key:literal, $spec:expr, $field:ident, $t:tt) => {
        opt!($key, $spec, input_options, set_input_options, $field, $t)
    };
}
macro_rules! graphics {
    ($key:literal, $spec:expr, $field:ident, $t:tt) => {
        opt!(
            $key,
            $spec,
            graphics_options,
            set_graphics_options,
            $field,
            $t
        )
    };
}
macro_rules! gui {
    ($key:literal, $spec:expr, $field:ident, $t:tt) => {
        opt!($key, $spec, gui_options, set_gui_options, $field, $t)
    };
}
macro_rules! chat {
    ($key:literal, $spec:expr, $field:ident, $t:tt) => {
        opt!($key, $spec, chat_options, set_chat_options, $field, $t)
    };
}
macro_rules! audio {
    ($key:literal, $spec:expr, $field:ident, $t:tt) => {
        opt!($key, $spec, audio_options, set_audio_options, $field, $t)
    };
}

fn cloud_index(status: CloudStatus) -> f64 {
    match status {
        CloudStatus::Off => 0.0,
        CloudStatus::Fast => 1.0,
        CloudStatus::Fancy => 2.0,
    }
}

/// Every `options.txt` key the typed options hold, in the engine's table order; key bindings
/// (`key_<mapping>`) are the registered key mappings ([`key_option_name`]).
fn table() -> Vec<Opt> {
    use Spec::{
        Bool, Fov, FrameLimit, Id, Int, LazyInt, Named, Scaled, Str, Unit, WheelSensitivity,
    };
    vec![
        graphics!("ao", Bool, smooth_lighting, bool),
        graphics!("biomeBlendRadius", Int(0, 7), biome_blend, i32),
        graphics!(
            "chunkSectionFadeInTime",
            Scaled(0, 40, 20.0),
            chunk_section_fade_in_time,
            f64
        ),
        graphics!("cutoutLeaves", Bool, cutout_leaves, bool),
        graphics!("enableVsync", Bool, vsync, bool),
        graphics!(
            "entityDistanceScaling",
            Scaled(2, 20, 4.0),
            entity_distance,
            f32
        ),
        graphics!("entityShadows", Bool, entity_shadows, bool),
        gui!("forceUnicodeFont", Bool, force_unicode_font, bool),
        gui!("japaneseGlyphVariants", Bool, japanese_glyph_variants, bool),
        graphics!("fov", Fov, fov, f32),
        graphics!("fovEffectScale", Unit, fov_effect_scale, f64),
        graphics!("darknessEffectScale", Unit, darkness_effect_scale, f64),
        graphics!("glintSpeed", Unit, glint_speed, f64),
        graphics!("glintStrength", Unit, glint_strength, f64),
        graphics!(
            "preferredGraphicsBackend",
            Named(GRAPHICS_BACKEND),
            preferred_graphics_backend,
            u8
        ),
        graphics!(
            "graphicsPreset",
            Named(GRAPHICS_PRESET),
            graphics_preset,
            u8
        ),
        graphics!(
            "prioritizeChunkUpdates",
            Id(3),
            prioritize_chunk_updates,
            u8
        ),
        graphics!("fullscreen", Bool, fullscreen, bool),
        graphics!("exclusiveFullscreen", Bool, exclusive_fullscreen, bool),
        graphics!(
            "macFullscreenMenuVisibility",
            Bool,
            mac_fullscreen_menu_visibility,
            bool
        ),
        graphics!("gamma", Unit, brightness, f32),
        gui!("guiScale", LazyInt(0), gui_scale, u32),
        gui!("debugGuiScale", LazyInt(-1), debug_gui_scale, i32),
        graphics!("maxAnisotropyBit", Int(1, 3), max_anisotropy_bit, i32),
        graphics!("textureFiltering", Id(3), texture_filtering, u8),
        graphics!("maxFps", FrameLimit, max_fps, u32),
        graphics!("improvedTransparency", Bool, improved_transparency, bool),
        graphics!(
            "inactivityFpsLimit",
            Named(INACTIVITY),
            inactivity_fps_limit,
            u8
        ),
        graphics!("mipmapLevels", Int(0, 4), mipmap_levels, i32),
        gui!("narrator", Id(4), narrator, u8),
        graphics!("particles", Id(3), particles, u8),
        gui!("reducedDebugInfo", Bool, reduced_debug_info, bool),
        Opt {
            key: "renderClouds",
            spec: Named(CLOUDS),
            get: |h| V::Num(cloud_index(h.graphics_options().clouds)),
            set: |h, v| {
                let mut o = h.graphics_options();
                if let V::Num(n) = v {
                    o.clouds = match n as i64 {
                        0 => CloudStatus::Off,
                        1 => CloudStatus::Fast,
                        _ => CloudStatus::Fancy,
                    };
                }
                h.set_graphics_options(o);
            },
        },
        graphics!("cloudRange", Int(2, 128), cloud_range, i32),
        graphics!(
            "renderDistance",
            Int(2, MAX_RENDER_DISTANCE),
            render_distance,
            i32
        ),
        graphics!("simulationDistance", Int(5, 32), simulation_distance, i32),
        gui!("screenEffectScale", Unit, screen_effect_scale, f32),
        audio!("soundDevice", Str, sound_device, str),
        graphics!("vignette", Bool, vignette, bool),
        graphics!("weatherRadius", Int(3, 10), weather_radius, i32),
        input!("autoJump", Bool, auto_jump, bool),
        input!("rotateWithMinecart", Bool, rotate_with_minecart, bool),
        input!("operatorItemsTab", Bool, operator_items_tab, bool),
        chat!("autoSuggestions", Bool, auto_suggestions, bool),
        chat!("chatColors", Bool, colors, bool),
        chat!("chatLinks", Bool, links, bool),
        chat!("chatLinksPrompt", Bool, links_prompt, bool),
        input!("discrete_mouse_scroll", Bool, discrete_scroll, bool),
        input!("invertXMouse", Bool, invert_x, bool),
        input!("invertYMouse", Bool, invert_y, bool),
        gui!("realmsNotifications", Bool, realms_notifications, bool),
        gui!("showSubtitles", Bool, show_subtitles, bool),
        audio!("directionalAudio", Bool, directional_audio, bool),
        graphics!("bobView", Bool, view_bobbing, bool),
        input!("toggleCrouch", Bool, toggle_crouch, bool),
        input!("toggleSprint", Bool, toggle_sprint, bool),
        input!("toggleAttack", Bool, toggle_attack, bool),
        input!("toggleUse", Bool, toggle_use, bool),
        input!("sprintWindow", Int(0, 10), sprint_window, i32),
        gui!(
            "darkMojangStudiosBackground",
            Bool,
            dark_mojang_studios_background,
            bool
        ),
        gui!("hideLightningFlashes", Bool, hide_lightning_flashes, bool),
        gui!("hideSplashTexts", Bool, hide_splash_texts, bool),
        input!("mouseSensitivity", Unit, sensitivity, f32),
        gui!("damageTiltStrength", Unit, damage_tilt_strength, f64),
        gui!("highContrast", Bool, high_contrast, bool),
        gui!(
            "highContrastBlockOutline",
            Bool,
            high_contrast_block_outline,
            bool
        ),
        gui!("narratorHotkey", Bool, narrator_hotkey, bool),
        gui!("lang", Str, language, str),
        chat!("chatVisibility", Id(3), visibility, u8),
        chat!("chatOpacity", Unit, opacity, f32),
        chat!("chatLineSpacing", Unit, line_spacing, f32),
        gui!("textBackgroundOpacity", Unit, text_background_opacity, f32),
        gui!(
            "backgroundForChatOnly",
            Bool,
            background_for_chat_only,
            bool
        ),
        gui!("advancedItemTooltips", Bool, advanced_item_tooltips, bool),
        input!("pauseOnLostFocus", Bool, pause_on_lost_focus, bool),
        chat!("chatHeightFocused", Unit, height_focused, f32),
        chat!("chatDelay", Scaled(0, 60, 10.0), delay, f64),
        chat!("chatHeightUnfocused", Unit, height_unfocused, f32),
        chat!("chatScale", Unit, scale, f32),
        chat!("chatWidth", Unit, width, f32),
        gui!(
            "notificationDisplayTime",
            Scaled(5, 100, 10.0),
            notification_display_time,
            f32
        ),
        Opt {
            key: "mainHand",
            spec: Named(MAIN_HAND),
            get: |h| {
                V::Num(if h.gui_options().main_hand_left {
                    0.0
                } else {
                    1.0
                })
            },
            set: |h, v| {
                let mut o = h.gui_options();
                if let V::Num(n) = v {
                    o.main_hand_left = n == 0.0;
                }
                h.set_gui_options(o);
            },
        },
        gui!("attackIndicator", Id(3), attack_indicator, u8),
        input!(
            "mouseWheelSensitivity",
            WheelSensitivity,
            mouse_wheel_sensitivity,
            f32
        ),
        input!("allowCursorChanges", Bool, allow_cursor_changes, bool),
        input!("quitShortcuts", Bool, quit_shortcuts, bool),
        input!(
            "ctrlClickEmulatesRightClick",
            Bool,
            ctrl_click_emulates_right_click,
            bool
        ),
        chat!("hideMatchedNames", Bool, hide_matched_names, bool),
        graphics!("showAutosaveIndicator", Bool, show_autosave_indicator, bool),
        gui!("allowServerListing", Bool, allow_server_listing, bool),
        gui!("inGameNotification", Bool, in_game_notification, bool),
        gui!("sharePresence", Named(PRESENCE), share_presence, u8),
        chat!("onlyShowSecureChat", Bool, only_show_secure_chat, bool),
        chat!("saveChatDrafts", Bool, save_chat_drafts, bool),
        gui!("panoramaScrollSpeed", Unit, panorama_scroll_speed, f64),
        gui!("telemetryOptInExtra", Bool, telemetry_opt_in_extra, bool),
        gui!("menuBackgroundBlurriness", Int(0, 10), menu_blur, i32),
        audio!("musicToast", Named(MUSIC_TOAST), music_toast, u8),
        audio!(
            "musicFrequency",
            Named(MUSIC_FREQUENCY),
            music_frequency,
            u8
        ),
        audio!("soundCategory_master", Unit, master_volume, f32),
        audio!("soundCategory_music", Unit, music_volume, f32),
        audio!("soundCategory_record", Unit, record_volume, f32),
        audio!("soundCategory_weather", Unit, weather_volume, f32),
        audio!("soundCategory_block", Unit, block_volume, f32),
        audio!("soundCategory_hostile", Unit, hostile_volume, f32),
        audio!("soundCategory_neutral", Unit, neutral_volume, f32),
        audio!("soundCategory_player", Unit, player_volume, f32),
        audio!("soundCategory_ambient", Unit, ambient_volume, f32),
        audio!("soundCategory_voice", Unit, voice_volume, f32),
        audio!("soundCategory_ui", Unit, ui_volume, f32),
        gui!("modelPart_cape", Bool, model_part_cape, bool),
        gui!("modelPart_jacket", Bool, model_part_jacket, bool),
        gui!("modelPart_left_sleeve", Bool, model_part_left_sleeve, bool),
        gui!(
            "modelPart_right_sleeve",
            Bool,
            model_part_right_sleeve,
            bool
        ),
        gui!(
            "modelPart_left_pants_leg",
            Bool,
            model_part_left_pants_leg,
            bool
        ),
        gui!(
            "modelPart_right_pants_leg",
            Bool,
            model_part_right_pants_leg,
            bool
        ),
        gui!("modelPart_hat", Bool, model_part_hat, bool),
    ]
}

/// A key mapping's option name: vanilla's as `options.txt` names it (`key_key.jump`), a mod's
/// as `key_` and the name `sunrise-mods.txt` saves its binding under (`key_key.<mod id>.<id>`),
/// which is unique where a mod's label translation key need not be.
fn key_option_name(row: &KeyMappingInfo) -> Option<String> {
    if let KeyMappingId::Vanilla(_) = &row.mapping {
        Some(format!("key_{}", row.name))
    } else if let KeyMappingId::Mod { owner, id, .. } = &row.mapping {
        Some(format!("key_key.{owner}.{id}"))
    } else {
        None
    }
}

/// The registered key mapping a `key_` option names.
fn key_row<'a>(keys: &'a [KeyMappingInfo], key: &str) -> Option<&'a KeyMappingInfo> {
    keys.iter()
        .find(|row| key_option_name(row).as_deref() == Some(key))
}

/// The key mappings, read only when `wanted` names a key option (or lists them all).
fn key_rows(host: &dyn ClientHost, all: bool, wanted: &[&str]) -> Vec<KeyMappingInfo> {
    if all || wanted.iter().any(|w| w.starts_with("key_")) {
        host.key_mappings()
    } else {
        Vec::new()
    }
}

/// What a key option accepts, as `options.txt`'s key options describe it.
fn key_accepts() -> Value {
    json!({ "type": "key", "example": "key.keyboard.w" })
}

/// One option for `options-get`: `{"value", "type", ...}`; None when unknown.
fn describe(
    host: &dyn ClientHost,
    table: &[Opt],
    keys: &[KeyMappingInfo],
    key: &str,
) -> Option<Value> {
    if key.starts_with("key_") {
        let row = key_row(keys, key)?;
        let bound = if let KeyMappingId::Vanilla(mapping) = &row.mapping {
            mapping.binding(host).ok()?.to_owned()
        } else if let KeyMappingId::Mod { mapping, .. } = &row.mapping {
            mapping.binding(host).ok()?.0.to_owned()
        } else {
            return None;
        };
        let mut out = key_accepts();
        out["value"] = json!(bound);
        return Some(out);
    }
    let opt = table.iter().find(|o| o.key == key)?;
    let mut out = opt.spec.accepts();
    out["value"] = opt.spec.show(&(opt.get)(host));
    Some(out)
}

/// `options-set KEY VALUE`: a refused value is an error naming what the option accepts, and the
/// option keeps its value.
fn set(
    host: &mut dyn ClientHost,
    table: &[Opt],
    keys: &[KeyMappingInfo],
    key: &str,
    text: &str,
) -> Result<(), String> {
    if key.starts_with("key_") {
        let row = key_row(keys, key).ok_or_else(|| format!("unknown option {key}"))?;
        let refused = || format!("{key} refuses {text:?}; it accepts {}", key_accepts());
        // A mod's key is bound with no modifiers held, as a key pressed alone in Controls.
        return if let KeyMappingId::Vanilla(_) = &row.mapping {
            host.set_key_mapping(&row.name, text).map_err(|_| refused())
        } else if let KeyMappingId::Mod { mapping, .. } = &row.mapping {
            mapping
                .set_binding(host, text, ClientModifiers::default())
                .map_err(|_| refused())
        } else {
            Err(format!("unknown option {key}"))
        };
    }
    let opt = table
        .iter()
        .find(|o| o.key == key)
        .ok_or_else(|| format!("unknown option {key}"))?;
    let value = opt
        .spec
        .parse(text)
        .ok_or_else(|| format!("{key} refuses {text:?}; it accepts {}", opt.spec.accepts()))?;
    (opt.set)(host, value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_refused_outside_what_the_option_accepts() {
        assert_eq!(Spec::Fov.parse("90"), Some(V::Num(90.0)));
        assert_eq!(Spec::Fov.parse("200"), None);
        assert_eq!(
            Spec::FrameLimit.parse("125"),
            Some(V::Num(120.0)),
            "IntRange steps of 10"
        );
        assert_eq!(Spec::Named(CLOUDS).parse("fast"), Some(V::Num(1.0)));
        assert_eq!(Spec::Named(CLOUDS).parse("fancy"), None);
        assert_eq!(Spec::Unit.parse("1.5"), None);
        assert_eq!(Spec::Unit.parse("NaN"), None);
        assert_eq!(Spec::Bool.parse("true"), Some(V::Bool(true)));
        assert_eq!(Spec::Id(3).parse("3"), None);
        assert_eq!(Spec::LazyInt(-1).parse("-1"), Some(V::Num(-1.0)));
    }

    #[test]
    fn options_describe_what_they_accept() {
        assert_eq!(
            Spec::Fov.accepts(),
            json!({ "type": "int", "min": 30, "max": 110 })
        );
        assert_eq!(Spec::Named(MAIN_HAND).show(&V::Num(1.0)), json!("right"));
        assert_eq!(Spec::Fov.show(&V::Num(70.0)), json!(70));
        assert_eq!(Spec::Unit.show(&V::Num(0.5)), json!(0.5));
        assert_eq!(Spec::Scaled(0, 60, 10.0).accepts()["max"], json!(6.0));
    }

    #[test]
    fn the_table_has_each_key_once() {
        let table = table();
        let mut keys: Vec<&str> = table.iter().map(|o| o.key).collect();
        let all = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), all);
        assert!(keys.contains(&"renderDistance") && keys.contains(&"soundCategory_ui"));
    }
}
