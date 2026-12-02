#[cfg(feature = "client")]
use super::ClientGame;
use mod_api::prelude;
use mod_api::{
    CameraType, ClientModifiers, HudMode, MappingError, ModKeyMappingRef, ModKeyRefusal, ScreenId,
    Text, *,
};
#[cfg(feature = "client")]
impl_shared_phase_contexts!(crate::game::client_side::ClientAt<'_, '_>);
impl_shared_phase_contexts!(crate::game::client_side::ClientAtRef<'_, '_>);

#[cfg(feature = "client")]
impl ClientReloadHost for crate::game::client_side::ClientAt<'_, '_> {
    fn render_assets(&self) -> &dyn RenderAssets {
        <Self as prelude::ServicesClientHost>::render_assets(self.g)
    }
    fn instance_groups(&self) -> &dyn InstanceGroups {
        <Self as prelude::ServicesClientHost>::instance_groups(self.g)
    }
    fn item_uses_block_light(&self, stack: &ItemStack, context: ItemDisplayContext) -> bool {
        <Self as prelude::ClientRenderClientHost>::item_uses_block_light(self.g, stack, context)
    }
    fn prepare_item(
        &self,
        stack: &ItemStack,
        display: ItemDisplayContext,
        seed: i32,
    ) -> Result<PreparedItemRef, ModelError> {
        <Self as prelude::ClientRenderClientHost>::prepare_item(self.g, stack, display, seed)
    }
    fn block_sprites(&self, blocks: &[BlockState]) -> Vec<Option<BlockSprites>> {
        <Self as prelude::ClientRenderClientHost>::block_sprites(self.g, blocks)
    }
    fn texture_sprites(&self, textures: &[&str]) -> Vec<Option<SpriteRef>> {
        <Self as prelude::ClientRenderClientHost>::texture_sprites(self.g, textures)
    }
    fn gui_sprite(&self, sprite: &Identifier) -> Option<AtlasRegion> {
        <Self as prelude::ClientRenderClientHost>::gui_sprite(self.g, sprite)
    }
    fn block_sprites_version(&self) -> u64 {
        <Self as prelude::ClientRenderClientHost>::block_sprites_version(self.g)
    }
}

#[cfg(feature = "client")]
impl ClientReloadListenerContext for crate::game::client_side::ClientAt<'_, '_> {
    fn dist(&self) -> Dist {
        <Self as prelude::ConfigHost>::dist(self.g)
    }
    fn game_version(&self) -> &'static str {
        <Self as prelude::ConfigHost>::game_version(self.g)
    }
    fn server_data_version(&self) -> i32 {
        <Self as prelude::ConfigHost>::server_data_version(self.g)
    }
    fn sunrise_version(&self) -> &'static str {
        <Self as prelude::ConfigHost>::sunrise_version(self.g)
    }
    fn game_tests_enabled(&self) -> bool {
        sunrise_level::runtime_env::runtime_environment::get().game_tests_enabled()
    }
    fn on(&self, mod_id: &str) -> bool {
        <Self as prelude::ConfigHost>::on(self.g, mod_id)
    }
    fn is_loaded(&self, id: &str) -> bool {
        <Self as prelude::LevelsHost>::is_loaded(self.g, id)
    }
    fn setting(&self, key: SettingKey) -> Result<SettingValue, SettingAccessError> {
        self.g.common.setting(key)
    }
    fn math_profile(&self) -> MathProfile {
        <Self as prelude::MathHost>::math_profile(self.g)
    }
    fn text_string(&self, text: &Text) -> String {
        <Self as prelude::TextHost>::text_string(self.g, text)
    }
    fn published(&self) -> Option<&dyn ClientReloadHost> {
        Some(self.g)
    }
}

#[cfg(feature = "client")]
impl ClientSetupContext for crate::game::client_side::ClientAt<'_, '_> {
    fn config_dir(&self) -> &std::path::Path {
        <Self as prelude::ConfigHost>::config_dir(self.g)
    }
    fn translate(&self, key: &str) -> Option<String> {
        <Self as prelude::ConfigClientHost>::translate(self.g, key)
    }
    fn enchantments(&self) -> Vec<EnchantmentInfo> {
        <Self as prelude::ItemsHost>::enchantments(self.g)
    }
    fn potions(&self) -> Vec<PotionInfo> {
        <Self as prelude::ItemsClientHost>::potions(self.g)
    }
    fn enchantment_min_cost(&self, id: &str, level: u32) -> Option<i32> {
        <Self as prelude::ItemsHost>::enchantment_min_cost(self.g, id, level)
    }
    fn enchantment_supports(&self, id: &str, item: ItemKey) -> bool {
        <Self as prelude::ItemsHost>::enchantment_supports(self.g, id, item)
    }
    fn sound_events(&self) -> Vec<Identifier> {
        <Self as prelude::EffectsClientHost>::sound_events(self.g)
    }
    fn audio_devices(&self) -> Vec<String> {
        <Self as prelude::EffectsClientHost>::audio_devices(self.g)
    }
    fn audio_device(&self) -> String {
        <Self as prelude::EffectsClientHost>::audio_device(self.g)
    }
    fn play_local_sound(&self, sound: &SoundPlay, after: u32) -> Option<SoundRef> {
        <Self as prelude::EffectsClientHost>::play_local_sound(self.g, sound, after)
    }
    fn muffle_sounds(&mut self, amount: f32, lowpass: f32, ticks: u32, exempt: &[&str]) -> bool {
        <Self as prelude::EffectsClientHost>::muffle_sounds(self.g, amount, lowpass, ticks, exempt)
    }
    fn particle_count(&self) -> u32 {
        <Self as prelude::EffectsClientHost>::particle_count(self.g)
    }
    fn clear_particles(&self) -> bool {
        <Self as prelude::EffectsClientHost>::clear_particles(self.g)
    }
    fn sound_state(&self, sound: SoundRef) -> Option<SoundState> {
        <Self as prelude::EffectsClientBackend>::sound_state(self.g, sound)
    }
    fn sound_stop(&self, sound: SoundRef) -> bool {
        <Self as prelude::EffectsClientBackend>::sound_stop(self.g, sound)
    }
    fn sound_fade(&self, sound: SoundRef, volume: f32, ticks: u32) -> bool {
        <Self as prelude::EffectsClientBackend>::sound_fade(self.g, sound, volume, ticks)
    }
    fn sound_move_to(&self, sound: SoundRef, position: [f64; 3]) -> bool {
        <Self as prelude::EffectsClientBackend>::sound_move_to(self.g, sound, position)
    }
    fn sound_set_pitch(&self, sound: SoundRef, pitch: f32) -> bool {
        <Self as prelude::EffectsClientBackend>::sound_set_pitch(self.g, sound, pitch)
    }
    fn vanilla_key_mapping_binding(
        &self,
        mapping: VanillaKeyMappingRef,
    ) -> Result<&str, MappingError> {
        <Self as prelude::ClientInputClientBackend>::vanilla_key_mapping_binding(self.g, mapping)
    }
    fn vanilla_key_mapping_is_down(
        &self,
        mapping: VanillaKeyMappingRef,
    ) -> Result<bool, MappingError> {
        <Self as prelude::ClientInputClientBackend>::vanilla_key_mapping_is_down(self.g, mapping)
    }
    fn vanilla_key_mapping_physical_down(
        &self,
        mapping: VanillaKeyMappingRef,
    ) -> Result<bool, MappingError> {
        <Self as prelude::ClientInputClientBackend>::vanilla_key_mapping_physical_down(
            self.g, mapping,
        )
    }
    fn vanilla_key_mapping_translated_key_message(
        &self,
        mapping: VanillaKeyMappingRef,
    ) -> Result<Text, MappingError> {
        <Self as prelude::ClientInputClientBackend>::vanilla_key_mapping_translated_key_message(
            self.g, mapping,
        )
    }
    fn mod_key_mapping_binding(
        &self,
        mapping: ModKeyMappingRef,
    ) -> Result<(&str, ClientModifiers), ModKeyRefusal> {
        <Self as prelude::ClientInputClientBackend>::mod_key_mapping_binding(self.g, mapping)
    }
    fn mod_key_mapping_is_down(&self, mapping: ModKeyMappingRef) -> Result<bool, ModKeyRefusal> {
        <Self as prelude::ClientInputClientBackend>::mod_key_mapping_is_down(self.g, mapping)
    }
    fn mod_key_mapping_translated_key_message(
        &self,
        mapping: ModKeyMappingRef,
    ) -> Result<Text, MappingError> {
        <Self as prelude::ClientInputClientBackend>::mod_key_mapping_translated_key_message(
            self.g, mapping,
        )
    }
    fn mod_key_mapping_consume_click(
        &mut self,
        mapping: ModKeyMappingRef,
    ) -> Result<bool, ModKeyRefusal> {
        <Self as prelude::ClientInputClientBackendMut>::mod_key_mapping_consume_click(self.g, mapping)
    }
    fn mod_key_mapping_set_binding(
        &mut self,
        mapping: ModKeyMappingRef,
        key: &str,
        modifiers: ClientModifiers,
    ) -> Result<(), ModKeyRefusal> {
        <Self as prelude::ClientInputClientBackendMut>::mod_key_mapping_set_binding(
            self.g, mapping, key, modifiers,
        )
    }
    fn mod_key_mapping_reset_binding(
        &mut self,
        mapping: ModKeyMappingRef,
    ) -> Result<(), ModKeyRefusal> {
        <Self as prelude::ClientInputClientBackendMut>::mod_key_mapping_reset_binding(self.g, mapping)
    }
    fn gui_ticks(&self) -> i32 {
        <Self as prelude::ClientViewClientHost>::gui_ticks(self.g)
    }
    fn hud_mode(&self) -> HudMode {
        <Self as prelude::ClientViewClientHost>::hud_mode(self.g)
    }
    fn set_hud_mode(&mut self, mode: HudMode) {
        <Self as prelude::ClientViewClientHost>::set_hud_mode(self.g, mode)
    }
    fn camera_type(&self) -> CameraType {
        <Self as prelude::ClientViewClientHost>::camera_type(self.g)
    }
    fn set_camera_type(&self, camera_type: CameraType) {
        <Self as prelude::ClientViewClientHost>::set_camera_type(self.g, camera_type)
    }
    fn is_paused(&self) -> bool {
        <Self as prelude::ClientViewClientHost>::is_paused(self.g)
    }
    fn menu_blur_radius(&self) -> f32 {
        <Self as prelude::ScreensClientHost>::menu_blur_radius(self.g)
    }
    fn window_focused(&self) -> bool {
        <Self as prelude::ScreensClientHost>::window_focused(self.g)
    }
    fn debug_overlay_visible(&self) -> bool {
        <Self as prelude::ScreensClientHost>::debug_overlay_visible(self.g)
    }
    fn is_key_down(&self, key: &str) -> bool {
        <Self as prelude::ScreensClientHost>::is_key_down(self.g, key)
    }
    fn observed_screen_id(&self) -> Option<ScreenId> {
        <Self as prelude::ScreensClientHost>::observed_screen_id(self.g)
    }
    fn mod_screen(&self) -> Option<&str> {
        <Self as prelude::ScreensClientHost>::mod_screen(self.g)
    }
    fn screen_title(&self) -> Option<String> {
        <Self as prelude::ScreensClientHost>::screen_title(self.g)
    }
}
