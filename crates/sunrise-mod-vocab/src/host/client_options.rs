//! Host method declarations; access defaults and game forwarders are generated.
#![allow(unused_variables)]
use crate::*;
/// The client host's methods of the `client_options` area, implemented by the game and reached through [`crate::ClientHost`].
#[sunrise_mod_api_macros::host_area]
pub trait ClientOptionsClientHost {
    /// Side: client.
    /// A snapshot of the current input preferences.
    fn input_options(&self) -> ClientInputOptions;
    /// Side: client.
    /// A snapshot of the current graphics preferences.
    fn graphics_options(&self) -> ClientGraphicsOptions;
    /// Side: client.
    /// Turns VSync on or off for this session only, without writing `options.txt`, and
    /// reconfigures the window's surface at once, as changing the option does
    /// (`Options.enableVsync`, `Minecraft.invalidateSurfaceConfiguration`). `None` goes back to
    /// the player's saved option. The options screen keeps showing and saving the player's own
    /// value; `graphics_options().vsync` reads the one in effect.
    fn set_session_vsync(&mut self, vsync: Option<bool>);
    /// Side: client.
    /// Sets how clouds are drawn for this session only, without writing `options.txt`
    /// (`Options.cloudStatus`); `None` goes back to the player's saved option. The options screen
    /// keeps showing and saving the player's own value. The next frame draws with it.
    fn set_session_clouds(&mut self, clouds: Option<CloudStatus>);
    /// Side: client.
    /// Turns view bobbing on or off for this session only, without writing `options.txt`
    /// (`Options.bobView`); `None` goes back to the player's saved option. The options screen
    /// keeps showing and saving the player's own value; `graphics_options().view_bobbing` reads
    /// the one in effect. The next frame's camera bobs, or not, with it.
    fn set_session_view_bobbing(&mut self, view_bobbing: Option<bool>);
    /// Side: client.
    /// How clouds are drawn now: the session's choice (`set_session_clouds`), else the option.
    fn cloud_status(&self) -> CloudStatus;
    /// Side: client.
    /// A snapshot of the current GUI and accessibility preferences. Its
    /// `gui_scale` is only the option, where 0 means automatic; read
    /// [`Self::gui_scale`] for the scale the window applies.
    fn gui_options(&self) -> ClientGuiOptions;
    /// Side: client.
    /// The GUI scale in effect (`Window.getGuiScale`), at least 1; none on a
    /// server or when no window exists. Vanilla's `Window.calculateScale`
    /// resolves it from the GUI Scale option and the window size: the option is
    /// a maximum (0 = automatic, not a guarantee), and with the Unicode font
    /// forced an odd result is raised by one. This read returns the scale the
    /// window applies, never a separate recomputation. Divide
    /// [`Self::window_size`] by this scale, rounding up, for the GUI-scaled
    /// width and height (`Window.getGuiScaledWidth/Height`); draw callbacks
    /// read their GUI dimensions from [`DrawContext::size`].
    fn gui_scale(&self) -> Option<u32>;
    /// Side: client.
    /// The window's width and height in framebuffer pixels (`Window.getWidth`
    /// and `Window.getHeight`), whatever the GUI scale; none on a server or
    /// when no window exists. Readable at any time: `window_resize` reports
    /// this same size, so the two always agree.
    fn window_size(&self) -> Option<[u32; 2]>;
    /// Side: client.
    /// A snapshot of the current chat preferences.
    fn chat_options(&self) -> ClientChatOptions;
    /// Side: client.
    /// A snapshot of the current audio preferences.
    fn audio_options(&self) -> ClientAudioOptions;
    /// Side: client.
    /// Sets the input preferences to `options`, as the Controls and Mouse Settings screens do:
    /// each field that differs from [`Self::input_options`] goes through its option
    /// (`OptionInstance.set`), `options.txt` is saved (`Options.save`) and the change applies at
    /// once. Fields equal to the current snapshot are left alone, so read, change one field and
    /// pass the snapshot back. A value the option refuses (a sensitivity outside 0 to 1) becomes
    /// that option's default, as `OptionInstance.set` does. `smooth_camera` is not an
    /// `options.txt` option (`Options.smoothCamera`): it changes for this run and is not saved.
    /// Does nothing on a host without a client. Writes one file: call it on a change, not
    /// every tick.
    fn set_input_options(&mut self, options: ClientInputOptions);
    /// Side: client.
    /// Sets the graphics preferences to `options`, as the Video Settings screen does, saving and
    /// applying as [`Self::set_input_options`] does (refused values become the default, equal
    /// fields are left alone). `vsync`, `view_bobbing` and `clouds` write the player's option:
    /// while a mod's [`Self::set_session_vsync`], [`Self::set_session_view_bobbing`] or
    /// [`Self::set_session_clouds`] value is set, that value stays in effect and the getter keeps
    /// reading it. A changed `fullscreen` switches the
    /// window as the Fullscreen option does.
    fn set_graphics_options(&mut self, options: ClientGraphicsOptions);
    /// Side: client.
    /// Sets the GUI, accessibility, language, skin and online preferences to `options`, as the
    /// options screens that hold them do (Video Settings, Accessibility, Language, Skin
    /// Customization, Online), saving and applying as [`Self::set_input_options`] does. A changed
    /// `language` is loaded, as the Language screen's Done does. `gui_scale` is the option
    /// (0 = automatic): read [`Self::gui_scale`] after it for the scale the window applies.
    fn set_gui_options(&mut self, options: ClientGuiOptions);
    /// Side: client.
    /// Sets the chat preferences to `options`, as the Chat Settings screen does, saving and
    /// applying as [`Self::set_input_options`] does; the chat shows what a changed visibility
    /// allows at once (`LocalPlayer.refreshChatAbilities`).
    fn set_chat_options(&mut self, options: ClientChatOptions);
    /// Side: client.
    /// Sets the audio preferences to `options`, as the Music & Sounds screen does, saving and
    /// applying as [`Self::set_input_options`] does: the volumes change what plays at once, and a
    /// changed `sound_device` opens that device as the Device button does.
    fn set_audio_options(&mut self, options: ClientAudioOptions);
    /// Side: client.
    /// Binds the vanilla mapping `name` (`key.jump`) to the key or mouse button `key`
    /// (`key.keyboard.j`, `key.mouse.left`, `key.keyboard.unknown` for none), as Key Binds does
    /// (`Options.setKey`): the new key counts from the next input and `options.txt` is saved.
    /// Returns [`MappingError::Unknown`] for a name that is not a vanilla mapping,
    /// [`MappingError::UnknownBinding`] for a key name Controls doesn't know and
    /// [`MappingError::Unavailable`] on a host without a client; a refusal changes nothing. A
    /// mod's own mappings are rebound with [`ModKeyMappingRef::set_binding`].
    fn set_key_mapping(&mut self, name: &str, key: &str) -> Result<(), MappingError>;
    /// Side: client.
    /// Opens one of vanilla's options screens or the credits, as its button on the options
    /// screen does, over the world or over the title screen. Its Done goes back to the options screen, and the options screen's Done to where it was
    /// opened from, as when the player walked there. A screen hook that cancels the opening
    /// leaves it unopened. Does nothing on a host without a client.
    #[game_method(open_vanilla_screen)]
    fn open_screen(&mut self, screen: VanillaScreen);
    /// Side: client.
    /// Whether a shader pack is currently loaded and active (Iris's
    /// `IrisApi.isShaderPackInUse()`). `false` on a server, when no renderer
    /// exists, or while no shader pack is running.
    fn shader_pack_active(&self) -> bool;
    /// Side: client.
    /// The active shader pack's cloud and shadow-pass state for the current frame, or `None`
    /// when no pack is active (the same rule as [`Self::shader_pack_active`]: `None` on the
    /// title screen and while unloading). Taken at the start of each frame's render; read it in
    /// the render callbacks to cull shadow-casting geometry against
    /// [`ShaderPackState::shadow`] and to skip clouds when [`ShaderPackState::hides_clouds`].
    /// Compare [`ShaderPackState::generation`] each frame to notice a pack loaded, switched or
    /// turned off.
    fn shader_pack_state(&self) -> Option<ShaderPackState>;
    /// Side: client.
    /// Read-only snapshot of the current effective user-adjustable renderer controls.
    fn render_controls(&self) -> RenderControlsState;
    /// Side: client.
    /// Read-only snapshot of the active graphics device and display capabilities.
    fn render_control_capabilities(&self) -> RenderControlCapabilities;
    /// Side: client.
    /// Apply a sparse update to user-adjustable renderer controls, persisting to
    /// `sunrise-graphics.txt` and applying live renderer effects without touching `None` fields.
    fn apply_render_controls(&mut self, change: &RenderControlsChange);
    /// Side: client.
    /// Apply a sparse update to persistent vanilla video options through vanilla validation,
    /// live effects (including texture atlas reload when mipmap levels change), and `options.txt`
    /// persistence without touching `None` fields. Session-only setters remain separate.
    fn apply_vanilla_video_options(&mut self, change: &VanillaVideoOptionsChange);
}
