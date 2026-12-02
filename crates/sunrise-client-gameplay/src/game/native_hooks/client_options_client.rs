use super::*;
use mod_api::{
    ClientAudioOptions, ClientChatOptions, ClientGraphicsOptions, ClientGuiOptions,
    ClientInputOptions, MappingError, ShaderPackState, VanillaScreen,
};
use sunrise_client::options_file::{OptionsFile, V};
use sunrise_client::options_ui::Page;
use sunrise_game_data::sound_source::SOUND_SOURCES;

/// Helpers for native mods, kept as stable as the hook points.
// Native mods use these; nothing in Sunrise does.
impl crate::game::ClientGame<'_> {
    /// The GUI scale in effect (`Window.getGuiScale`): the scale the window
    /// applies from the GUI Scale option and its size, at least 1; none on a
    /// server or when no window exists. `gui_options().gui_scale` is only the
    /// option, where 0 means automatic.
    pub(in crate::game) fn gui_scale(&self) -> Option<u32> {
        // The size the renderer applies, as the drawing code reads it: it keeps its previous
        // configuration when the window reports a size it cannot draw at.
        let framebuffer = self
            .client
            .window
            .0
            .as_ref()
            .and_then(|_| self.renderer_framebuffer());
        resolved_gui_scale(
            framebuffer,
            self.client.settings.gui_scale,
            self.client.settings.force_unicode,
        )
    }
    /// `Window.getWidth` and `getHeight`: the window's framebuffer pixels, the size
    /// `window_resize` reports; none on a server or when no window exists.
    pub(in crate::game) fn window_size(&self) -> Option<[u32; 2]> {
        let size = self.client.window.0.as_ref()?.inner_size();
        Some([size.width, size.height])
    }
    /// A snapshot of the current graphics preferences.
    pub(in crate::game) fn graphics_options(&self) -> ClientGraphicsOptions {
        let s = &self.client.settings;
        let mut o = ClientGraphicsOptions::default();
        o.fov = s.fov;
        o.render_distance = s.render_distance;
        o.simulation_distance = s.simulation_distance;
        o.brightness = s.gamma as f32;
        o.max_fps = s.max_fps;
        o.vsync = self.effective_vsync();
        o.fullscreen = s.fullscreen;
        o.view_bobbing = self.effective_view_bobbing();
        o.smooth_lighting = s.smooth_lighting;
        o.particles = s.particles;
        o.entity_distance = s.entity_distance as f32;
        o.biome_blend = s.biome_blend;
        o.clouds = self.cloud_status();
        o.cloud_range = s.cloud_range;
        o.entity_shadows = s.entity_shadows;
        o.graphics_preset = choice("graphicsPreset", &s.graphics_preset);
        o.prioritize_chunk_updates = s.prioritize_chunk_updates;
        o.improved_transparency = s.improved_transparency;
        o.cutout_leaves = s.cutout_leaves;
        o.chunk_section_fade_in_time = s.chunk_fade;
        o.vignette = s.vignette;
        o.weather_radius = s.weather_radius;
        o.mipmap_levels = s.mipmap_levels;
        o.max_anisotropy_bit = s.file.int("maxAnisotropyBit");
        o.texture_filtering = s.file.int("textureFiltering") as u8;
        o.inactivity_fps_limit = choice("inactivityFpsLimit", &s.inactivity_fps_limit);
        o.exclusive_fullscreen = s.file.bool("exclusiveFullscreen");
        o.preferred_graphics_backend = s.file.int("preferredGraphicsBackend") as u8;
        o.fov_effect_scale = s.file.double("fovEffectScale");
        o.darkness_effect_scale = s.file.double("darknessEffectScale");
        o.glint_speed = s.file.double("glintSpeed");
        o.glint_strength = s.file.double("glintStrength");
        o.show_autosave_indicator = s.autosave_indicator;
        o.mac_fullscreen_menu_visibility = s.file.bool("macFullscreenMenuVisibility");
        o
    }

    /// VSync in effect: the session's (`set_session_vsync`), else the player's option.
    pub(in crate::game) fn effective_vsync(&self) -> bool {
        self.client
            .session_video
            .vsync
            .unwrap_or(self.client.settings.vsync)
    }

    /// The Clouds option in effect, as `options.txt` names it (`false`, `fast`, `true`).
    pub(in crate::game) fn effective_clouds(&self) -> &str {
        self.client
            .session_video
            .clouds
            .unwrap_or(self.client.settings.clouds.as_str())
    }

    /// `Options.enableVsync` for this session only, and the surface reconfigured at once, or,
    /// from a frame callback while `Renderer::render` has the renderer out, as soon as it is
    /// back ([`Self::apply_pending_present_mode`]).
    pub(in crate::game) fn set_session_vsync(&mut self, vsync: Option<bool>) {
        self.client.session_video.vsync = vsync;
        let vsync = self.effective_vsync();
        if let Some(renderer) = &mut self.client.renderer.0 {
            renderer.set_present_mode(vsync, self.client.settings.sunrise.present_mode);
        } else if self.client.render_snapshot.get().is_some() {
            self.client.present_mode_pending = true;
        }
    }

    /// Reconfigures the surface for a VSync change made while `Renderer::render` had the
    /// renderer out; `Game::render` calls it once the renderer is back.
    pub(in crate::game) fn apply_pending_present_mode(&mut self) {
        if !std::mem::take(&mut self.client.present_mode_pending) {
            return;
        }
        let vsync = self.effective_vsync();
        if let Some(renderer) = &mut self.client.renderer.0 {
            renderer.set_present_mode(vsync, self.client.settings.sunrise.present_mode);
        }
    }

    /// `Options.cloudStatus` for this session only.
    pub(in crate::game) fn set_session_clouds(&mut self, clouds: Option<mod_api::CloudStatus>) {
        self.client.session_video.clouds = clouds.map(|clouds| match clouds {
            mod_api::CloudStatus::Off => "false",
            mod_api::CloudStatus::Fast => "fast",
            mod_api::CloudStatus::Fancy => "true",
        });
    }

    /// View bobbing in effect: the session's (`set_session_view_bobbing`), else the player's
    /// option (`Options.bobView`).
    pub(in crate::game) fn effective_view_bobbing(&self) -> bool {
        self.client
            .session_video
            .view_bobbing
            .unwrap_or(self.client.settings.view_bobbing)
    }

    /// `Options.bobView` for this session only; the next frame's camera reads it.
    pub(in crate::game) fn set_session_view_bobbing(&mut self, view_bobbing: Option<bool>) {
        self.client.session_video.view_bobbing = view_bobbing;
    }

    /// The clouds in effect (`Options.getCloudsType`).
    pub(in crate::game) fn cloud_status(&self) -> mod_api::CloudStatus {
        match self.effective_clouds() {
            "false" => mod_api::CloudStatus::Off,
            "fast" => mod_api::CloudStatus::Fast,
            _ => mod_api::CloudStatus::Fancy,
        }
    }
    /// A snapshot of the current GUI and accessibility preferences.
    pub(in crate::game) fn gui_options(&self) -> ClientGuiOptions {
        gui_options_snapshot(&self.client.settings)
    }
    /// A snapshot of the current chat preferences.
    pub(in crate::game) fn chat_options(&self) -> ClientChatOptions {
        let s = &self.client.settings;
        let mut o = ClientChatOptions::default();
        o.visibility = s.chat_visibility;
        o.colors = s.chat_colors;
        o.links = s.chat_links;
        o.opacity = s.chat_opacity as f32;
        o.scale = s.chat_scale as f32;
        o.width = s.chat_width as f32;
        o.height_focused = s.chat_height_focused as f32;
        o.height_unfocused = s.chat_height_unfocused as f32;
        o.line_spacing = s.chat_line_spacing as f32;
        o.delay = s.chat_delay;
        o.links_prompt = s.chat_links_prompt;
        o.auto_suggestions = s.auto_suggestions;
        o.only_show_secure_chat = s.file.bool("onlyShowSecureChat");
        o.save_chat_drafts = s.file.bool("saveChatDrafts");
        o.hide_matched_names = s.file.bool("hideMatchedNames");
        o
    }
    /// A snapshot of the current audio preferences.
    pub(in crate::game) fn audio_options(&self) -> ClientAudioOptions {
        let s = &self.client.settings;
        let mut o = ClientAudioOptions::default();
        o.master_volume = s.master_volume as f32;
        for (volume, i) in audio_volumes(&mut o).into_iter().zip(1..) {
            *volume = s.volumes[i] as f32;
        }
        o.sound_device.clone_from(&s.sound_device);
        o.directional_audio = s.file.bool("directionalAudio");
        o.music_toast = s.file.int("musicToast") as u8;
        o.music_frequency = s.file.int("musicFrequency") as u8;
        o
    }
    /// A snapshot of the current input preferences.
    pub(in crate::game) fn input_options(&self) -> ClientInputOptions {
        let s = &self.client.settings;
        let mut o = ClientInputOptions::default();
        o.sensitivity = s.sensitivity as f32;
        o.invert_x = s.invert_x;
        o.invert_y = s.invert_y;
        o.mouse_wheel_sensitivity = s.mouse_wheel_sensitivity as f32;
        o.discrete_scroll = s.discrete_scroll;
        o.toggle_crouch = s.toggle_crouch;
        o.toggle_sprint = s.toggle_sprint;
        o.auto_jump = s.auto_jump;
        o.smooth_camera = self.client.smooth_camera;
        o.toggle_attack = s.toggle_attack;
        o.toggle_use = s.toggle_use;
        o.sprint_window = s.sprint_window;
        o.operator_items_tab = s.operator_items_tab;
        o.rotate_with_minecart = s.file.bool("rotateWithMinecart");
        o.allow_cursor_changes = s.allow_cursor_changes;
        o.ctrl_click_emulates_right_click = s.ctrl_click_emulates_right_click;
        o.quit_shortcuts = s.quit_shortcuts;
        o.pause_on_lost_focus = s.file.bool("pauseOnLostFocus");
        o
    }
    /// `options.txt` as it is now, with `change` writing the fields a mod changed, committed as
    /// the options screen commits a change (`OptionInstance.set`, `Options.save`); `language`
    /// says the language changed, so it is loaded again.
    fn commit_options(&mut self, language: bool, change: impl FnOnce(&mut Changes)) {
        let mut changes = Changes(self.client.settings.to_file());
        change(&mut changes);
        let settings = self.client.settings.with_file(changes.0);
        if let Err(error) = self.commit_option_change(settings, language, false) {
            log::warn!("Sunrise: a mod's option change was not applied: {error}");
        }
    }
    /// `set_input_options`: the Controls and Mouse Settings options.
    pub(in crate::game) fn set_input_options(&mut self, options: ClientInputOptions) {
        let now = self.input_options();
        self.client.smooth_camera = options.smooth_camera;
        self.commit_options(false, |c| {
            c.double(
                "mouseSensitivity",
                now.sensitivity,
                options.sensitivity.into(),
            );
            c.bool("invertXMouse", now.invert_x, options.invert_x);
            c.bool("invertYMouse", now.invert_y, options.invert_y);
            c.double(
                "mouseWheelSensitivity",
                now.mouse_wheel_sensitivity,
                options.mouse_wheel_sensitivity.into(),
            );
            c.bool(
                "discrete_mouse_scroll",
                now.discrete_scroll,
                options.discrete_scroll,
            );
            c.bool("toggleCrouch", now.toggle_crouch, options.toggle_crouch);
            c.bool("toggleSprint", now.toggle_sprint, options.toggle_sprint);
            c.bool("autoJump", now.auto_jump, options.auto_jump);
            c.bool("toggleAttack", now.toggle_attack, options.toggle_attack);
            c.bool("toggleUse", now.toggle_use, options.toggle_use);
            c.int("sprintWindow", now.sprint_window, options.sprint_window);
            c.bool(
                "operatorItemsTab",
                now.operator_items_tab,
                options.operator_items_tab,
            );
            c.bool(
                "rotateWithMinecart",
                now.rotate_with_minecart,
                options.rotate_with_minecart,
            );
            c.bool(
                "allowCursorChanges",
                now.allow_cursor_changes,
                options.allow_cursor_changes,
            );
            c.bool(
                "ctrlClickEmulatesRightClick",
                now.ctrl_click_emulates_right_click,
                options.ctrl_click_emulates_right_click,
            );
            c.bool("quitShortcuts", now.quit_shortcuts, options.quit_shortcuts);
            c.bool(
                "pauseOnLostFocus",
                now.pause_on_lost_focus,
                options.pause_on_lost_focus,
            );
        });
    }
    /// `set_graphics_options`: the Video Settings options.
    pub(in crate::game) fn set_graphics_options(&mut self, options: ClientGraphicsOptions) {
        let now = self.graphics_options();
        self.commit_options(false, |c| {
            // `fov` is an int option; the snapshot's float holds a whole number.
            c.int("fov", now.fov as i32, options.fov as i32);
            c.int(
                "renderDistance",
                now.render_distance,
                options.render_distance,
            );
            c.int(
                "simulationDistance",
                now.simulation_distance,
                options.simulation_distance,
            );
            c.double("gamma", now.brightness, options.brightness.into());
            c.int("maxFps", now.max_fps as i32, options.max_fps as i32);
            c.bool("enableVsync", now.vsync, options.vsync);
            c.bool("fullscreen", now.fullscreen, options.fullscreen);
            c.bool("bobView", now.view_bobbing, options.view_bobbing);
            c.bool("ao", now.smooth_lighting, options.smooth_lighting);
            c.int("particles", now.particles.into(), options.particles.into());
            c.double(
                "entityDistanceScaling",
                now.entity_distance,
                options.entity_distance.into(),
            );
            c.int("biomeBlendRadius", now.biome_blend, options.biome_blend);
            c.int(
                "renderClouds",
                clouds_id(now.clouds),
                clouds_id(options.clouds),
            );
            c.int("cloudRange", now.cloud_range, options.cloud_range);
            c.bool("entityShadows", now.entity_shadows, options.entity_shadows);
            c.int(
                "graphicsPreset",
                now.graphics_preset.into(),
                options.graphics_preset.into(),
            );
            c.int(
                "prioritizeChunkUpdates",
                now.prioritize_chunk_updates.into(),
                options.prioritize_chunk_updates.into(),
            );
            c.bool(
                "improvedTransparency",
                now.improved_transparency,
                options.improved_transparency,
            );
            c.bool("cutoutLeaves", now.cutout_leaves, options.cutout_leaves);
            c.double(
                "chunkSectionFadeInTime",
                now.chunk_section_fade_in_time,
                options.chunk_section_fade_in_time,
            );
            c.bool("vignette", now.vignette, options.vignette);
            c.int("weatherRadius", now.weather_radius, options.weather_radius);
            c.int("mipmapLevels", now.mipmap_levels, options.mipmap_levels);
            c.int(
                "maxAnisotropyBit",
                now.max_anisotropy_bit,
                options.max_anisotropy_bit,
            );
            c.int(
                "textureFiltering",
                now.texture_filtering.into(),
                options.texture_filtering.into(),
            );
            c.int(
                "inactivityFpsLimit",
                now.inactivity_fps_limit.into(),
                options.inactivity_fps_limit.into(),
            );
            c.bool(
                "exclusiveFullscreen",
                now.exclusive_fullscreen,
                options.exclusive_fullscreen,
            );
            c.int(
                "preferredGraphicsBackend",
                now.preferred_graphics_backend.into(),
                options.preferred_graphics_backend.into(),
            );
            c.double(
                "fovEffectScale",
                now.fov_effect_scale,
                options.fov_effect_scale,
            );
            c.double(
                "darknessEffectScale",
                now.darkness_effect_scale,
                options.darkness_effect_scale,
            );
            c.double("glintSpeed", now.glint_speed, options.glint_speed);
            c.double("glintStrength", now.glint_strength, options.glint_strength);
            c.bool(
                "showAutosaveIndicator",
                now.show_autosave_indicator,
                options.show_autosave_indicator,
            );
            c.bool(
                "macFullscreenMenuVisibility",
                now.mac_fullscreen_menu_visibility,
                options.mac_fullscreen_menu_visibility,
            );
        });
    }
    /// `set_gui_options`: the GUI, accessibility, language, skin and online options.
    pub(in crate::game) fn set_gui_options(&mut self, options: ClientGuiOptions) {
        let now = self.gui_options();
        self.commit_options(options.language != now.language, |c| {
            c.int("guiScale", now.gui_scale as i32, options.gui_scale as i32);
            c.int(
                "attackIndicator",
                now.attack_indicator.into(),
                options.attack_indicator.into(),
            );
            // MAIN_HAND's names are `left`, `right`.
            c.int(
                "mainHand",
                i32::from(!now.main_hand_left),
                i32::from(!options.main_hand_left),
            );
            c.bool(
                "reducedDebugInfo",
                now.reduced_debug_info,
                options.reduced_debug_info,
            );
            c.bool(
                "advancedItemTooltips",
                now.advanced_item_tooltips,
                options.advanced_item_tooltips,
            );
            c.bool("highContrast", now.high_contrast, options.high_contrast);
            c.bool("showSubtitles", now.show_subtitles, options.show_subtitles);
            c.double(
                "notificationDisplayTime",
                now.notification_display_time,
                options.notification_display_time.into(),
            );
            c.double(
                "textBackgroundOpacity",
                now.text_background_opacity,
                options.text_background_opacity.into(),
            );
            c.bool(
                "backgroundForChatOnly",
                now.background_for_chat_only,
                options.background_for_chat_only,
            );
            c.int("menuBackgroundBlurriness", now.menu_blur, options.menu_blur);
            c.double(
                "screenEffectScale",
                now.screen_effect_scale,
                options.screen_effect_scale.into(),
            );
            c.double(
                "damageTiltStrength",
                now.damage_tilt_strength,
                options.damage_tilt_strength,
            );
            c.bool(
                "forceUnicodeFont",
                now.force_unicode_font,
                options.force_unicode_font,
            );
            c.bool(
                "japaneseGlyphVariants",
                now.japanese_glyph_variants,
                options.japanese_glyph_variants,
            );
            c.int("narrator", now.narrator.into(), options.narrator.into());
            c.bool(
                "narratorHotkey",
                now.narrator_hotkey,
                options.narrator_hotkey,
            );
            c.bool(
                "highContrastBlockOutline",
                now.high_contrast_block_outline,
                options.high_contrast_block_outline,
            );
            c.bool(
                "hideLightningFlashes",
                now.hide_lightning_flashes,
                options.hide_lightning_flashes,
            );
            c.bool(
                "hideSplashTexts",
                now.hide_splash_texts,
                options.hide_splash_texts,
            );
            c.bool(
                "darkMojangStudiosBackground",
                now.dark_mojang_studios_background,
                options.dark_mojang_studios_background,
            );
            c.double(
                "panoramaScrollSpeed",
                now.panorama_scroll_speed,
                options.panorama_scroll_speed,
            );
            c.int(
                "debugGuiScale",
                now.debug_gui_scale,
                options.debug_gui_scale,
            );
            c.string("lang", &now.language, &options.language);
            for ((key, now), wanted) in model_parts(&now).into_iter().zip(model_parts(&options)) {
                c.bool(key, now, wanted.1);
            }
            c.bool(
                "realmsNotifications",
                now.realms_notifications,
                options.realms_notifications,
            );
            c.bool(
                "allowServerListing",
                now.allow_server_listing,
                options.allow_server_listing,
            );
            c.int(
                "sharePresence",
                now.share_presence.into(),
                options.share_presence.into(),
            );
            c.bool(
                "inGameNotification",
                now.in_game_notification,
                options.in_game_notification,
            );
            c.bool(
                "telemetryOptInExtra",
                now.telemetry_opt_in_extra,
                options.telemetry_opt_in_extra,
            );
        });
    }
    /// `set_chat_options`: the Chat Settings options.
    pub(in crate::game) fn set_chat_options(&mut self, options: ClientChatOptions) {
        let now = self.chat_options();
        self.commit_options(false, |c| {
            c.int(
                "chatVisibility",
                now.visibility.into(),
                options.visibility.into(),
            );
            c.bool("chatColors", now.colors, options.colors);
            c.bool("chatLinks", now.links, options.links);
            c.double("chatOpacity", now.opacity, options.opacity.into());
            c.double("chatScale", now.scale, options.scale.into());
            c.double("chatWidth", now.width, options.width.into());
            c.double(
                "chatHeightFocused",
                now.height_focused,
                options.height_focused.into(),
            );
            c.double(
                "chatHeightUnfocused",
                now.height_unfocused,
                options.height_unfocused.into(),
            );
            c.double(
                "chatLineSpacing",
                now.line_spacing,
                options.line_spacing.into(),
            );
            c.double("chatDelay", now.delay, options.delay);
            c.bool("chatLinksPrompt", now.links_prompt, options.links_prompt);
            c.bool(
                "autoSuggestions",
                now.auto_suggestions,
                options.auto_suggestions,
            );
            c.bool(
                "onlyShowSecureChat",
                now.only_show_secure_chat,
                options.only_show_secure_chat,
            );
            c.bool(
                "saveChatDrafts",
                now.save_chat_drafts,
                options.save_chat_drafts,
            );
            c.bool(
                "hideMatchedNames",
                now.hide_matched_names,
                options.hide_matched_names,
            );
        });
    }
    /// `set_audio_options`: the Music & Sounds options.
    pub(in crate::game) fn set_audio_options(&mut self, mut options: ClientAudioOptions) {
        let mut now = self.audio_options();
        self.commit_options(false, |c| {
            c.double(
                "soundCategory_master",
                now.master_volume,
                options.master_volume.into(),
            );
            let wanted = audio_volumes(&mut options).map(|volume| *volume);
            for ((now, wanted), source) in audio_volumes(&mut now)
                .into_iter()
                .zip(wanted)
                .zip(&SOUND_SOURCES[1..])
            {
                c.double(&format!("soundCategory_{source}"), *now, wanted.into());
            }
            c.string("soundDevice", &now.sound_device, &options.sound_device);
            c.bool(
                "directionalAudio",
                now.directional_audio,
                options.directional_audio,
            );
            c.int(
                "musicToast",
                now.music_toast.into(),
                options.music_toast.into(),
            );
            c.int(
                "musicFrequency",
                now.music_frequency.into(),
                options.music_frequency.into(),
            );
        });
    }
    /// `Options.setKey`: vanilla mapping `name` bound to `key`, saved.
    pub(in crate::game) fn set_key_mapping(
        &mut self,
        name: &str,
        key: &str,
    ) -> Result<(), MappingError> {
        if !self.common.options.execution_role.is_client() {
            return Err(MappingError::Unavailable);
        }
        if keybinds::VanillaMappingSlot::by_name(name).is_none() {
            return Err(MappingError::Unknown { key: name.into() });
        }
        let settings = self
            .client
            .settings
            .with_option(&format!("key_{name}"), key)
            .map_err(|_| MappingError::UnknownBinding {
                binding: key.into(),
            })?;
        if let Err(error) = self.commit_option_change(settings, false, false) {
            log::warn!("Sunrise: a mod's key binding was not applied: {error}");
        }
        Ok(())
    }
    /// `open_screen`: the options screen's sub-screen, as its button opens it.
    pub(in crate::game) fn open_vanilla_screen(&mut self, screen: VanillaScreen) {
        self.open_options_page(match screen {
            VanillaScreen::Video => Page::Video,
            VanillaScreen::Controls => Page::Controls,
            VanillaScreen::KeyBinds => Page::KeyBinds,
            VanillaScreen::Sounds => Page::Sound,
            VanillaScreen::Language => Page::Language,
            VanillaScreen::Chat => Page::Chat,
            VanillaScreen::SkinCustomization => Page::Skin,
            VanillaScreen::Accessibility => Page::Accessibility,
            VanillaScreen::Online => Page::Online,
            VanillaScreen::PackSelection => Page::Packs,
            VanillaScreen::CreditsAndAttribution => Page::Credits,
            // `VanillaScreen` is `#[non_exhaustive]` in the mod API crate: a screen added there
            // before this engine maps it opens nothing, as the doc says for a host without it.
            _ => return,
        });
    }
    /// Whether a shader pack is currently loaded and active (`IrisApi.isShaderPackInUse()`).
    /// Returns `false` while the panorama shows (the title screen, waiting on a server, or a
    /// screen that asks for it) even if a loaded pack remains cached, matching the renderer,
    /// which suppresses the pack whenever `frame.title` is set.
    pub(in crate::game) fn shader_pack_active(&self) -> bool {
        match self.client.renderer.0.as_ref() {
            Some(renderer) => {
                shader_pack_in_use(self.shows_panorama(), renderer.shader_pack_kind())
            }
            // While `Renderer::render` has the renderer out, the frame's own state says it.
            None => self.shader_pack_state().is_some(),
        }
    }
    /// The active shader pack's cloud and shadow-pass state, as the latest frame's render
    /// callbacks read it; `None` while the panorama shows even when a pack remains loaded.
    pub(in crate::game) fn shader_pack_state(&self) -> Option<ShaderPackState> {
        pack_state_in_view(self.shows_panorama(), self.client.pack_frame_state.get())
    }
    /// Whether the active shader pack bound the mod pipeline in `slot` to one of its programs.
    pub(in crate::game) fn pack_slot_bound(&self, slot: usize) -> bool {
        self.shader_pack_state().is_some() && self.client.pack_frame_slots.borrow().contains(&slot)
    }
    /// How the active translated shader pack binds mod pipeline `slot`: the renderer's own answer,
    /// or while `Renderer::render` has it out, the frame snapshot's.
    pub(in crate::game) fn pack_override_state(&self, slot: usize) -> mod_api::PackOverrideState {
        if let Some(renderer) = self.client.renderer.0.as_ref() {
            return renderer.pack_override_state(slot);
        }
        if !self
            .mod_gpu()
            .is_some_and(sunrise_client_render::gfx::ModGpuResources::pack_iris)
        {
            mod_api::PackOverrideState::NoPack
        } else if self.client.pack_frame_slots.borrow().contains(&slot) {
            mod_api::PackOverrideState::Bound
        } else {
            mod_api::PackOverrideState::UnboundPack
        }
    }

    /// Read-only snapshot of the current effective user-adjustable renderer controls.
    pub(in crate::game) fn render_controls(&self) -> mod_api::RenderControlsState {
        use mod_api::{
            AntiAliasingMode, EntityCullingOption, FrameGenerationMode, FramePacingOption,
            GpuCullingOption, HdrOutputOption, LeafCullingOption, ParticleCullingOption,
            PresentModeOption, RenderControlsState, UpscalingMode,
        };
        use sunrise_client::graphics as g;

        let s = &self.client.settings.sunrise;
        let antialiasing = if s.taa {
            AntiAliasingMode::Taa
        } else if s.fxaa {
            AntiAliasingMode::Fxaa
        } else {
            AntiAliasingMode::Off
        };
        let mut out = RenderControlsState::default();
        out.sky = s.sky;
        out.fog = s.fog;
        out.weather = s.weather;
        out.animated_textures = s.animated_textures;
        out.dither_cutout_mips = s.dither_cutout_mips;
        out.resolution_scale = s.resolution_scale.clamp(50, 200) as u16;
        out.dynamic_resolution = s.dynamic_resolution;
        out.target_fps = s.target_fps.clamp(30, 240) as u16;
        out.antialiasing = antialiasing;
        out.upscaling = match s.upscaling {
            g::Upscaling::Native => UpscalingMode::Native,
            g::Upscaling::Quality => UpscalingMode::Quality,
            g::Upscaling::Balanced => UpscalingMode::Balanced,
            g::Upscaling::Performance => UpscalingMode::Performance,
            g::Upscaling::UltraPerformance => UpscalingMode::UltraPerformance,
        };
        out.upscaling_sharpness = s.upscaling_sharpness.clamp(0, 100) as u8;
        out.screenshot_quality = s.screenshot_quality.clamp(1, 8) as u8;
        out.frame_generation = match s.frame_generation {
            g::FrameGeneration::Off => FrameGenerationMode::Off,
            g::FrameGeneration::Fsr31 => FrameGenerationMode::Fsr31,
        };
        out.chunk_updates = s.chunk_updates as u16;
        out.upload_budget_kib = s.upload_budget_kib;
        out.workers = s.workers as u16;
        out.cave_culling = s.cave_culling;
        out.gpu_culling = match s.gpu_culling {
            g::GpuCullingMode::Off => GpuCullingOption::Off,
            g::GpuCullingMode::On => GpuCullingOption::On,
            g::GpuCullingMode::Auto => GpuCullingOption::Auto,
        };
        out.entity_culling = match s.entity_culling {
            g::EntityCullingMode::Off => EntityCullingOption::Off,
            g::EntityCullingMode::Synchronous => EntityCullingOption::Synchronous,
            g::EntityCullingMode::Asynchronous => EntityCullingOption::Asynchronous,
        };
        out.entity_culling_precheck = s.entity_culling_precheck as u16;
        out.particle_culling = match s.particle_culling {
            g::ParticleCullingMode::Off => ParticleCullingOption::Off,
            g::ParticleCullingMode::Synchronous => ParticleCullingOption::Synchronous,
            g::ParticleCullingMode::Asynchronous => ParticleCullingOption::Asynchronous,
        };
        out.leaf_culling = match s.leaf_culling {
            g::LeafCullingMode::Off => LeafCullingOption::Off,
            g::LeafCullingMode::Hidden => LeafCullingOption::Hidden,
            g::LeafCullingMode::Solid => LeafCullingOption::Solid,
            g::LeafCullingMode::SolidAggressive => LeafCullingOption::SolidAggressive,
            g::LeafCullingMode::Hollow => LeafCullingOption::Hollow,
        };
        out.opaque_ice = s.opaque_ice;
        out.cache_shulker_boxes = s.cache_shulker_boxes;
        out.cache_signs = s.cache_signs;
        out.cache_decorated_pots = s.cache_decorated_pots;
        out.cache_bells = s.cache_bells;
        out.cache_chests = s.cache_chests;
        out.cache_banners = s.cache_banners;
        out.cache_copper_golem_statues = s.cache_copper_golem_statues;
        out.battery_mode = s.battery;
        out.present_mode = match s.present_mode {
            g::PresentMode::Auto => PresentModeOption::Auto,
            g::PresentMode::Fifo => PresentModeOption::Fifo,
            g::PresentMode::Mailbox => PresentModeOption::Mailbox,
            g::PresentMode::Immediate => PresentModeOption::Immediate,
        };
        out.pacing = match s.pacing {
            g::Pacing::Efficient => FramePacingOption::Efficient,
            g::Pacing::Precise => FramePacingOption::Precise,
        };
        out.translucent_batching = s.translucent_batching;
        out.hdr = match s.hdr {
            g::HdrMode::Off => HdrOutputOption::Off,
            g::HdrMode::On => HdrOutputOption::On,
            g::HdrMode::Auto => HdrOutputOption::Auto,
        };
        out.hdr_smooth_gradients = s.hdr_smooth_gradients;
        out.hdr_black_level = s.hdr_black_level;
        out.hdr_peak = s.hdr_peak;
        out.hdr_paper_white = s.hdr_paper_white;
        out.hdr_ui_nits = s.hdr_ui_nits;
        out.hdr_lighting = s.hdr_lighting;
        out.dynamic_lights = self.client.settings.extras.dynamic_lights;
        out.hide_block_particles = self.client.settings.extras.hide_block_particles;
        out
    }

    /// Read-only snapshot of the active graphics device and display capabilities.
    pub(in crate::game) fn render_control_capabilities(
        &self,
    ) -> mod_api::RenderControlCapabilities {
        use mod_api::{GpuCullingSupport, RenderControlCapabilities};
        use sunrise_client::graphics as g;

        let output = self.client.chat_ui.options.effective_output();
        let mut caps = RenderControlCapabilities::default();
        caps.gpu_culling = match g::gpu_culling_offer() {
            g::GpuCullingOffer::Unsupported => GpuCullingSupport::Unsupported,
            g::GpuCullingOffer::Software => GpuCullingSupport::Software,
            g::GpuCullingOffer::OutOfMemory => GpuCullingSupport::OutOfMemory,
            g::GpuCullingOffer::Dx12 => GpuCullingSupport::Dx12,
            g::GpuCullingOffer::DeviceLost => GpuCullingSupport::DeviceLost,
            g::GpuCullingOffer::Offered => GpuCullingSupport::Offered,
        };
        caps.translucent_batching_offered = g::translucent_batching_offered();
        caps.hdr_offered = output.hdr_offered();
        caps.hdr_active = output.hdr_on();
        caps.wide_frame_supported = output.wide_frame_supported();
        caps.hdr_held = output.hdr_held();
        caps.hdr_pack_lights = output.pack_lights();
        caps
    }

    /// Apply a sparse update to user-adjustable renderer controls, persisting to
    /// `sunrise-graphics.txt` and applying live effects without overwriting `None` fields.
    pub(in crate::game) fn apply_render_controls(
        &mut self,
        change: &mod_api::RenderControlsChange,
    ) {
        use mod_api::{
            AntiAliasingMode, EntityCullingOption, FrameGenerationMode, FramePacingOption,
            GpuCullingOption, HdrOutputOption, LeafCullingOption, ParticleCullingOption,
            PresentModeOption, UpscalingMode,
        };
        use sunrise_client::graphics as g;

        let mut dither_changed = false;
        let s = &mut self.client.settings.sunrise;
        if let Some(v) = change.sky {
            s.sky = v;
        }
        if let Some(v) = change.fog {
            s.fog = v;
        }
        if let Some(v) = change.weather {
            s.weather = v;
        }
        if let Some(v) = change.animated_textures {
            s.animated_textures = v;
        }
        if let Some(v) = change.dither_cutout_mips
            && s.dither_cutout_mips != v
        {
            s.dither_cutout_mips = v;
            dither_changed = true;
        }
        if let Some(v) = change.resolution_scale {
            s.resolution_scale = u32::from(v);
        }
        if let Some(v) = change.dynamic_resolution {
            s.dynamic_resolution = v;
        }
        if let Some(v) = change.target_fps {
            s.target_fps = u32::from(v);
        }
        if let Some(aa) = change.antialiasing {
            match aa {
                AntiAliasingMode::Off => {
                    s.fxaa = false;
                    s.taa = false;
                }
                AntiAliasingMode::Fxaa => {
                    s.fxaa = true;
                    s.taa = false;
                }
                AntiAliasingMode::Taa => {
                    s.fxaa = false;
                    s.taa = true;
                }
            }
        }
        if let Some(v) = change.upscaling {
            s.upscaling = match v {
                UpscalingMode::Native => g::Upscaling::Native,
                UpscalingMode::Quality => g::Upscaling::Quality,
                UpscalingMode::Balanced => g::Upscaling::Balanced,
                UpscalingMode::Performance => g::Upscaling::Performance,
                UpscalingMode::UltraPerformance => g::Upscaling::UltraPerformance,
            };
        }
        if let Some(v) = change.upscaling_sharpness {
            s.upscaling_sharpness = u32::from(v);
        }
        if let Some(v) = change.screenshot_quality {
            s.screenshot_quality = u32::from(v);
        }
        if let Some(v) = change.frame_generation {
            s.frame_generation = match v {
                FrameGenerationMode::Off => g::FrameGeneration::Off,
                FrameGenerationMode::Fsr31 => g::FrameGeneration::Fsr31,
            };
        }
        if let Some(v) = change.chunk_updates {
            s.chunk_updates = u32::from(v);
        }
        if let Some(v) = change.upload_budget_kib {
            s.upload_budget_kib = v;
        }
        if let Some(v) = change.workers {
            s.workers = u32::from(v);
        }
        if let Some(v) = change.cave_culling {
            s.cave_culling = v;
        }
        if let Some(v) = change.gpu_culling {
            s.gpu_culling = match v {
                GpuCullingOption::Off => g::GpuCullingMode::Off,
                GpuCullingOption::On => g::GpuCullingMode::On,
                GpuCullingOption::Auto => g::GpuCullingMode::Auto,
            };
        }
        if let Some(v) = change.entity_culling {
            s.entity_culling = match v {
                EntityCullingOption::Off => g::EntityCullingMode::Off,
                EntityCullingOption::Synchronous => g::EntityCullingMode::Synchronous,
                EntityCullingOption::Asynchronous => g::EntityCullingMode::Asynchronous,
            };
        }
        if let Some(v) = change.entity_culling_precheck {
            s.entity_culling_precheck = u32::from(v);
        }
        if let Some(v) = change.particle_culling {
            s.particle_culling = match v {
                ParticleCullingOption::Off => g::ParticleCullingMode::Off,
                ParticleCullingOption::Synchronous => g::ParticleCullingMode::Synchronous,
                ParticleCullingOption::Asynchronous => g::ParticleCullingMode::Asynchronous,
            };
        }
        if let Some(v) = change.leaf_culling {
            s.leaf_culling = match v {
                LeafCullingOption::Off => g::LeafCullingMode::Off,
                LeafCullingOption::Hidden => g::LeafCullingMode::Hidden,
                LeafCullingOption::Solid => g::LeafCullingMode::Solid,
                LeafCullingOption::SolidAggressive => g::LeafCullingMode::SolidAggressive,
                LeafCullingOption::Hollow => g::LeafCullingMode::Hollow,
            };
        }
        if let Some(v) = change.opaque_ice {
            s.opaque_ice = v;
        }
        if let Some(v) = change.cache_shulker_boxes {
            s.cache_shulker_boxes = v;
        }
        if let Some(v) = change.cache_signs {
            s.cache_signs = v;
        }
        if let Some(v) = change.cache_decorated_pots {
            s.cache_decorated_pots = v;
        }
        if let Some(v) = change.cache_bells {
            s.cache_bells = v;
        }
        if let Some(v) = change.cache_chests {
            s.cache_chests = v;
        }
        if let Some(v) = change.cache_banners {
            s.cache_banners = v;
        }
        if let Some(v) = change.cache_copper_golem_statues {
            s.cache_copper_golem_statues = v;
        }
        if let Some(v) = change.battery_mode {
            s.battery = v;
        }
        if let Some(v) = change.present_mode {
            s.present_mode = match v {
                PresentModeOption::Auto => g::PresentMode::Auto,
                PresentModeOption::Fifo => g::PresentMode::Fifo,
                PresentModeOption::Mailbox => g::PresentMode::Mailbox,
                PresentModeOption::Immediate => g::PresentMode::Immediate,
            };
        }
        if let Some(v) = change.pacing {
            s.pacing = match v {
                FramePacingOption::Efficient => g::Pacing::Efficient,
                FramePacingOption::Precise => g::Pacing::Precise,
            };
        }
        if let Some(v) = change.translucent_batching {
            s.translucent_batching = v;
        }
        if let Some(v) = change.hdr {
            s.hdr = match v {
                HdrOutputOption::Off => g::HdrMode::Off,
                HdrOutputOption::On => g::HdrMode::On,
                HdrOutputOption::Auto => g::HdrMode::Auto,
            };
        }
        if let Some(v) = change.hdr_smooth_gradients {
            s.hdr_smooth_gradients = v;
        }
        if let Some(v) = change.hdr_black_level {
            s.hdr_black_level = v;
        }
        if let Some(v) = change.hdr_peak {
            s.hdr_peak = v;
        }
        if let Some(v) = change.hdr_paper_white {
            s.hdr_paper_white = v;
        }
        if let Some(v) = change.hdr_ui_nits {
            s.hdr_ui_nits = v;
        }
        if let Some(v) = change.hdr_lighting {
            s.hdr_lighting = v;
        }
        s.normalize();

        if let Some(v) = change.dynamic_lights {
            self.client.settings.extras.dynamic_lights = v;
        }
        if let Some(v) = change.hide_block_particles {
            self.client.settings.extras.hide_block_particles = v;
        }

        if self.client.settings.render_overrides_active {
            self.client.settings.sunrise_saved = self.client.settings.sunrise.clone();
        }
        if dither_changed {
            sunrise_client::mipmap::set_dither_cutouts(
                self.client.settings.sunrise.dither_cutout_mips,
            );
        }
        if self.client.screen == Screen::Mod {
            // Vanilla `OptionsSubScreen.removed` saves when the screen closes rather than on
            // every slider drag step.
            self.client.mod_settings_dirty = true;
        } else {
            self.client
                .settings
                .save(&sunrise_gameplay_common::game::options_path());
        }
        self.apply_settings();
        if dither_changed {
            self.reload_packs();
        }
    }

    /// Apply a sparse update to persistent vanilla video options through vanilla validation,
    /// live effects, and `options.txt` persistence without touching `None` fields.
    pub(in crate::game) fn apply_vanilla_video_options(
        &mut self,
        change: &mod_api::VanillaVideoOptionsChange,
    ) {
        let max_rd = if self.client.settings.render_overrides_active {
            128
        } else {
            sunrise_client::options_ui::VANILLA_MAX_RENDER_DISTANCE
        };
        if let Some(rd) = change.render_distance {
            self.client
                .settings
                .set_render_distance(i32::from(rd).clamp(2, max_rd));
        }
        if self.client.screen == Screen::Mod {
            self.client.mod_settings_dirty = true;
        } else {
            self.client
                .settings
                .save(&sunrise_gameplay_common::game::options_path());
        }
        self.apply_settings();
    }
}

/// The fields a mod's `set_*_options` changed, written into `options.txt` through each option
/// (`OptionsFile::set`, `OptionInstance.set`): a field equal to the snapshot's is not written.
struct Changes(OptionsFile);

impl Changes {
    fn bool(&mut self, key: &str, now: bool, wanted: bool) {
        if wanted != now {
            self.0.set(key, V::Bool(wanted));
        }
    }
    fn int(&mut self, key: &str, now: i32, wanted: i32) {
        if wanted != now {
            self.0.set(key, V::Int(wanted));
        }
    }
    /// `now` as the snapshot holds it (an `f32` widened, or an `f64`).
    fn double(&mut self, key: &str, now: impl Into<f64>, wanted: f64) {
        if wanted.to_bits() != now.into().to_bits() {
            self.0.set(key, V::Double(wanted));
        }
    }
    fn string(&mut self, key: &str, now: &str, wanted: &str) {
        if wanted != now {
            self.0.set(key, V::Str(wanted.to_owned()));
        }
    }
}

/// The snapshot's volumes after master, in `SOUND_SOURCES` order (`music` to `ui`).
fn audio_volumes(o: &mut ClientAudioOptions) -> [&mut f32; 10] {
    [
        &mut o.music_volume,
        &mut o.record_volume,
        &mut o.weather_volume,
        &mut o.block_volume,
        &mut o.hostile_volume,
        &mut o.neutral_volume,
        &mut o.player_volume,
        &mut o.ambient_volume,
        &mut o.voice_volume,
        &mut o.ui_volume,
    ]
}

/// The snapshot's skin parts with their `options.txt` keys (`Options.modelParts`).
fn model_parts(o: &ClientGuiOptions) -> [(&'static str, bool); 7] {
    [
        ("modelPart_cape", o.model_part_cape),
        ("modelPart_jacket", o.model_part_jacket),
        ("modelPart_left_sleeve", o.model_part_left_sleeve),
        ("modelPart_right_sleeve", o.model_part_right_sleeve),
        ("modelPart_left_pants_leg", o.model_part_left_pants_leg),
        ("modelPart_right_pants_leg", o.model_part_right_pants_leg),
        ("modelPart_hat", o.model_part_hat),
    ]
}

/// `renderClouds`' stored id (`false`, `fast`, `true`).
fn clouds_id(clouds: mod_api::CloudStatus) -> i32 {
    match clouds {
        mod_api::CloudStatus::Off => 0,
        mod_api::CloudStatus::Fast => 1,
        mod_api::CloudStatus::Fancy => 2,
    }
}

/// An enum option's id for the name the typed settings keep (`graphicsPreset`'s `fancy` is 1).
fn choice(key: &str, name: &str) -> u8 {
    OptionsFile::choice(key, name).map_or(0, |id| id as u8)
}

/// Pure lifecycle rule for [`ClientGame::shader_pack_state`]: the same as `shader_pack_in_use`'s.
pub(in crate::game) fn pack_state_in_view(
    on_title_screen: bool,
    state: Option<ShaderPackState>,
) -> Option<ShaderPackState> {
    state.filter(|_| !on_title_screen)
}

/// Pure lifecycle rule for [`ClientGame::shader_pack_active`]: a loaded pack is inactive while the
/// panorama shows (the renderer suppresses it via `!frame.title` rather than dropping it when
/// leaving a world).
pub(in crate::game) fn shader_pack_in_use(
    on_title_screen: bool,
    loaded_pack: Option<&str>,
) -> bool {
    !on_title_screen && loaded_pack.is_some()
}

/// Convert live client settings into the API-owned GUI snapshot.
pub(in crate::game) fn gui_options_snapshot(
    s: &sunrise_client::settings::Settings,
) -> ClientGuiOptions {
    let f = &s.file;
    let mut o = ClientGuiOptions::default();
    o.gui_scale = s.gui_scale;
    o.attack_indicator = s.attack_indicator;
    o.main_hand_left = s.main_hand_left;
    o.reduced_debug_info = s.reduced_debug_info;
    o.advanced_item_tooltips = f.bool("advancedItemTooltips");
    o.high_contrast = s.high_contrast;
    o.show_subtitles = s.show_subtitles;
    o.notification_display_time = s.notification_display_time as f32;
    o.text_background_opacity = s.text_background_opacity as f32;
    o.background_for_chat_only = f.bool("backgroundForChatOnly");
    o.menu_blur = s.menu_blur;
    o.screen_effect_scale = f.double("screenEffectScale") as f32;
    // The factor the engine's own hurt tilt reads (`fov.rs`, `bob_hurt`).
    o.damage_tilt_strength = f.double("damageTiltStrength");
    o.force_unicode_font = s.force_unicode;
    o.japanese_glyph_variants = s.japanese_glyphs;
    o.narrator = f.int("narrator") as u8;
    o.narrator_hotkey = f.bool("narratorHotkey");
    o.high_contrast_block_outline = f.bool("highContrastBlockOutline");
    o.hide_lightning_flashes = f.bool("hideLightningFlashes");
    o.hide_splash_texts = f.bool("hideSplashTexts");
    o.dark_mojang_studios_background = f.bool("darkMojangStudiosBackground");
    o.panorama_scroll_speed = f.double("panoramaScrollSpeed");
    o.debug_gui_scale = f.int("debugGuiScale");
    o.language.clone_from(&s.language);
    o.model_part_cape = f.bool("modelPart_cape");
    o.model_part_jacket = f.bool("modelPart_jacket");
    o.model_part_left_sleeve = f.bool("modelPart_left_sleeve");
    o.model_part_right_sleeve = f.bool("modelPart_right_sleeve");
    o.model_part_left_pants_leg = f.bool("modelPart_left_pants_leg");
    o.model_part_right_pants_leg = f.bool("modelPart_right_pants_leg");
    o.model_part_hat = f.bool("modelPart_hat");
    o.realms_notifications = f.bool("realmsNotifications");
    o.allow_server_listing = f.bool("allowServerListing");
    o.share_presence = f.int("sharePresence") as u8;
    o.in_game_notification = f.bool("inGameNotification");
    o.telemetry_opt_in_extra = f.bool("telemetryOptInExtra");
    o
}

/// `Window.getGuiScale` for a framebuffer (`None` without a window): the
/// window's own `GuiSize` resolution, the same one it draws with.
pub(in crate::game) fn resolved_gui_scale(
    framebuffer: Option<[u32; 2]>,
    gui_scale: u32,
    unicode: bool,
) -> Option<u32> {
    framebuffer.map(|size| sunrise_client::window::GuiSize::new(size, gui_scale, unicode).scale)
}
