//! Built-in Just Enough Items (JEI) 26.3 recipe viewer and plugin library mod for Sunrise.
//!
//! Ported from Just Enough Items 26.3 (MIT License, Copyright (c) 2014-2015 mezz) onto Sunrise's
//! typed mod API, reusing Sunrise's recipe tables, item rendering, screen widgets, tags,
//! components, and `Wire` payloads.

pub mod api;
pub mod bookmarks;
pub mod config;
pub mod gui;
pub mod layout;
pub mod network;
pub mod options_screen;
pub mod registry;
pub mod search;
pub mod vanilla;

pub use api::{
    AliasRegistration, AnimatedDrawable, CatalystRegistration, CategoryIcon, CategoryRegistration,
    ClickableArea, CustomIngredient, Drawable, ErasedRecipe, ExtraIngredientRegistration, Focus,
    FocusGroup, GhostIngredientHandler, GhostTarget, GlobalGuiHandler, GuiContainerHandler,
    GuiHandlerRegistration, IngredientRegistration, IngredientTypeHandler, IngredientTypeId,
    JeiPlugin, RecipeCategory, RecipeIngredientRole, RecipeLayoutBuilder, RecipeRegistration,
    RecipeSlot, RecipeTransferError, RecipeTransferHandler, RecipeTypeId, Rect2i, RegisteredRecipe,
    StartDirection, SubtypeInterpreter, SubtypeManager, SubtypeRegistration, TickTimer,
    TransferRegistration, TypedIngredient, UidContext, draw_animated, draw_flame, draw_output_slot,
    draw_plus_sign, draw_recipe_arrow, draw_slot, recipe_types,
};
pub use bookmarks::{BookmarkEntry, BookmarkList};
pub use config::{HideMode, IngredientBlacklist, JeiClientConfig, SearchMode};
pub use layout::{OverlayLayout, RecipeGuiLayout};
pub use registry::{IndexedRecipe, JeiRegistry};
pub use search::{SearchEntry, SearchPrefix, SearchQuery, SearchTerm};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Mod ID matching `extras/mods/jei/sunrise-mod.toml`.
pub const MOD_ID: &str = "jei";
/// Mod version matching `builtin/jei/sunrise-mod.toml`.
pub const MOD_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Mod side matching `builtin/jei/sunrise-mod.toml`.
pub const MOD_SIDE: mod_api::Side = mod_api::Side::Both;

/// Client-side mod event posted by JEI (`host.post(&mut event)`) to discover [`JeiPlugin`]s.
///
/// This is the single plugin discovery mechanism for JEI on Sunrise:
/// - Add-on mods declare `jei` (required or `optional = true`) in `sunrise-mod.toml`
///   `[dependencies]` and subscribe with `#[subscribe]` on their `impl Hooks`:
///   ```ignore
///   #[subscribe]
///   fn on_jei_plugins(
///       &self,
///       _host: &mut dyn mod_api::ClientHost,
///       event: &mut jei::RegisterJeiPluginsEvent,
///   ) {
///       event.register(Arc::new(MyJeiPlugin));
///   }
///   ```
/// - Ordering (priority then mod load order), skipping disabled add-on mods, and per-listener
///   panic isolation are provided by Sunrise's mod-event bus (`sunrise-mod-api/src/parts/mod_events.rs`).
/// - When JEI itself is toggled off, JEI's hooks do not run, so this event is never posted and
///   optional add-on listeners never fire.
#[derive(mod_api::Event)]
#[event(id = "jei:register_plugins", side = client)]
#[non_exhaustive]
pub struct RegisterJeiPluginsEvent {
    plugins: Vec<Arc<dyn JeiPlugin>>,
}

impl RegisterJeiPluginsEvent {
    /// Create an empty plugin collection event.
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
        }
    }

    /// Register a [`JeiPlugin`]. Duplicate plugin UIDs replace the earlier registration.
    pub fn register(&mut self, plugin: Arc<dyn JeiPlugin>) {
        let uid = plugin.plugin_uid();
        self.plugins.retain(|p| p.plugin_uid() != uid);
        self.plugins.push(plugin);
    }

    /// Collected plugins in dispatch order.
    pub fn plugins(&self) -> &[Arc<dyn JeiPlugin>] {
        &self.plugins
    }

    /// Consume the event and return the collected plugins.
    pub fn into_plugins(self) -> Vec<Arc<dyn JeiPlugin>> {
        self.plugins
    }
}

impl Default for RegisterJeiPluginsEvent {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide JEI runtime shared by the built-in mod and any dependent native mod
/// (`mezz.jei.api.runtime.IJeiRuntime`, `IRecipesGui`, `IIngredientFilter`).
///
/// Both [`runtime()`] and [`JeiPlugin::on_runtime_available`] hand out this same singleton.
pub struct JeiRuntime {
    registrations: AtomicU64,
}

impl JeiRuntime {
    fn new() -> Self {
        Self {
            registrations: AtomicU64::new(0),
        }
    }

    /// Number of times `JeiMod::register` has executed on this runtime instance.
    pub fn registration_count(&self) -> u64 {
        self.registrations.load(Ordering::Acquire)
    }

    /// Memory address of this runtime singleton, useful for verifying cross-dylib identity.
    pub fn instance_addr(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    /// Open JEI's recipe viewer showing recipes that produce `ingredient`
    /// (`IRecipesGui.show(IFocus)` with [`RecipeIngredientRole::Output`]).
    /// Returns `false` when no matching recipes exist.
    pub fn show_recipes(
        &self,
        host: &mut dyn mod_api::ClientHost,
        ingredient: &TypedIngredient,
    ) -> bool {
        self.show_focus(host, Focus::output(ingredient.clone()))
    }

    /// Open JEI's recipe viewer showing recipes that consume or are catalyzed by `ingredient`
    /// (`IRecipesGui.show(IFocus)` with [`RecipeIngredientRole::Input`]).
    /// Returns `false` when no matching recipes exist.
    pub fn show_uses(
        &self,
        host: &mut dyn mod_api::ClientHost,
        ingredient: &TypedIngredient,
    ) -> bool {
        self.show_focus(host, Focus::input(ingredient.clone()))
    }

    /// Open JEI's recipe viewer for an explicit [`Focus`] (`IRecipesGui.show`).
    /// Returns `false` when no matching recipes exist.
    pub fn show_focus(&self, host: &mut dyn mod_api::ClientHost, focus: Focus) -> bool {
        gui::show_focus(host, focus)
    }

    /// Open JEI's recipe viewer showing all recipes in `recipe_types` (`IRecipesGui.showTypes`).
    /// Returns `false` when none of `recipe_types` have recipes.
    pub fn show_categories(
        &self,
        host: &mut dyn mod_api::ClientHost,
        recipe_types: &[RecipeTypeId],
    ) -> bool {
        gui::show_categories(host, recipe_types)
    }

    /// Return the current ingredient-list search text (`IIngredientFilter.getFilterText`).
    pub fn filter_text(&self) -> String {
        gui::filter_text()
    }

    /// Set the ingredient-list search text (`IIngredientFilter.setFilterText`), refiltering the
    /// list and updating the open search box widget if present.
    pub fn set_filter_text(&self, host: &mut dyn mod_api::ClientHost, text: &str) {
        gui::set_filter_text(host, text);
    }

    /// Return all ingredients matching the current filter (`IIngredientFilter.getFilteredIngredients`).
    pub fn filtered_ingredients(&self) -> Vec<TypedIngredient> {
        gui::filtered_ingredients()
    }

    /// Hide `ingredients` from JEI's ingredient list at runtime without rebuilding the registry
    /// (`IIngredientManager.removeIngredientsAtRuntime`). Returns how many newly became hidden.
    pub fn hide_ingredients(
        &self,
        host: &dyn mod_api::ClientHost,
        ingredients: &[TypedIngredient],
    ) -> usize {
        gui::hide_ingredients(host, ingredients)
    }

    /// Re-show previously runtime-hidden `ingredients` without rebuilding the registry
    /// (`IIngredientManager.addIngredientsAtRuntime`). Returns how many were unhidden.
    pub fn show_ingredients(
        &self,
        host: &dyn mod_api::ClientHost,
        ingredients: &[TypedIngredient],
    ) -> usize {
        gui::show_ingredients(host, ingredients)
    }

    /// Whether `ingredient` is currently hidden (either by the player's edit-mode blacklist or by
    /// a mod calling [`Self::hide_ingredients`]).
    pub fn is_ingredient_hidden(
        &self,
        host: &dyn mod_api::ClientHost,
        ingredient: &TypedIngredient,
    ) -> bool {
        gui::is_ingredient_hidden(host, ingredient)
    }
}

static RUNTIME: OnceLock<JeiRuntime> = OnceLock::new();

/// Access the process-wide [`JeiRuntime`] singleton.
pub fn runtime() -> &'static JeiRuntime {
    RUNTIME.get_or_init(JeiRuntime::new)
}

/// Built-in JEI mod entry point.
#[derive(Default)]
pub struct JeiMod;

#[mod_api::sunrise_mod]
impl mod_api::Hooks for JeiMod {
    fn register(&self, registrar: &mut dyn mod_api::Registrar, ctx: &mod_api::RegistrationContext) {
        runtime().registrations.fetch_add(1, Ordering::AcqRel);
        gui::register_controls_and_payloads(registrar, ctx);
    }

    fn client_player_logging_in(
        &self,
        host: &mut dyn mod_api::ClientHost,
        _event: &mut mod_api::ClientPlayerLoggingInEvent,
    ) {
        gui::rebuild_registry(host);
        gui::request_cheat_permission(host);
    }

    fn recipes_received(
        &self,
        host: &mut dyn mod_api::ClientHost,
        _event: &mut mod_api::RecipesReceivedEvent<'_>,
    ) {
        gui::rebuild_registry(host);
    }

    fn client_resources_reloaded(
        &self,
        _host: &dyn mod_api::ClientReloadHost,
        _event: &mut mod_api::ClientResourcesReloadedEvent,
    ) {
        gui::mark_needs_rebuild();
    }

    fn client_tick_post(
        &self,
        host: &mut dyn mod_api::ClientHost,
        _event: &mut mod_api::ClientTickPostEvent,
    ) {
        if gui::take_needs_rebuild() {
            gui::rebuild_registry(host);
        }
    }

    fn client_player_logging_out(
        &self,
        host: &mut dyn mod_api::ClientHost,
        _event: &mut mod_api::ClientPlayerLoggingOutEvent,
    ) {
        gui::clear_runtime_state(host);
    }

    fn client_stopping(
        &self,
        host: &mut dyn mod_api::ClientHost,
        _event: &mut mod_api::ClientStoppingEvent,
    ) {
        gui::clear_runtime_state(host);
    }

    fn screen_init_post(
        &self,
        host: &dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenInitPostEvent<'_>,
    ) {
        gui::on_screen_init_post(host, event.screen, event.widgets);
    }

    fn screen_closing(
        &self,
        _host: &dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenClosingEvent<'_>,
    ) {
        gui::on_screen_closing(event.screen);
    }

    fn screen_exclusion_areas(
        &self,
        host: &dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenExclusionAreasEvent<'_>,
    ) {
        gui::on_screen_exclusion_areas(host, event.screen, event.areas);
    }

    fn screen_render_inventory_mob_effects(
        &self,
        _host: &dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenRenderInventoryMobEffectsEvent<'_>,
    ) -> mod_api::Flow {
        gui::on_render_inventory_mob_effects(
            event.screen,
            event.available_space,
            &mut event.compact,
        );
        mod_api::Flow::Continue
    }

    fn screen_render_foreground(
        &self,
        host: &dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenRenderForegroundEvent<'_>,
    ) {
        gui::on_screen_render_foreground(host, event.draw, event.screen);
    }

    fn screen_render_post(
        &self,
        host: &dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenRenderPostEvent<'_>,
    ) {
        gui::on_screen_render_post(host, event.draw, event.screen);
    }

    fn screen_key_pressed_pre(
        &self,
        host: &mut dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenKeyPressedPreEvent<'_>,
    ) -> mod_api::Flow {
        let mut canceled = false;
        gui::on_screen_key_pressed_pre(
            host,
            event.screen,
            event.key,
            event.modifiers,
            &mut canceled,
        );
        if canceled {
            mod_api::Flow::Cancel
        } else {
            mod_api::Flow::Continue
        }
    }

    fn screen_mouse_button_pressed_pre(
        &self,
        host: &mut dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenMouseButtonPressedPreEvent<'_>,
    ) -> mod_api::Flow {
        let mut canceled = false;
        gui::on_screen_mouse_button_pressed_pre(
            host,
            event.screen,
            event.button,
            event.modifiers,
            &mut canceled,
        );
        if canceled {
            mod_api::Flow::Cancel
        } else {
            mod_api::Flow::Continue
        }
    }

    fn screen_mouse_button_released_pre(
        &self,
        host: &mut dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenMouseButtonReleasedPreEvent<'_>,
    ) -> mod_api::Flow {
        let mut canceled = false;
        gui::on_screen_mouse_button_released_pre(host, event.screen, event.button, &mut canceled);
        if canceled {
            mod_api::Flow::Cancel
        } else {
            mod_api::Flow::Continue
        }
    }

    fn screen_mouse_scrolled_pre(
        &self,
        _host: &mut dyn mod_api::ClientHost,
        event: &mut mod_api::ScreenMouseScrolledPreEvent<'_>,
    ) -> mod_api::Flow {
        let mut canceled = false;
        gui::on_screen_mouse_scrolled_pre(event.screen, event.scroll, &mut canceled);
        if canceled {
            mod_api::Flow::Cancel
        } else {
            mod_api::Flow::Continue
        }
    }

    fn datapack_sync(
        &self,
        _host: &mut dyn mod_api::ServerHost,
        event: &mut mod_api::DatapackSyncEvent,
    ) {
        // Request vanilla recipe types from the server (matching JEI NeoForge OnDatapackSyncEvent).
        for kind in [
            recipe_types::CRAFTING,
            recipe_types::STONECUTTING,
            recipe_types::SMELTING,
            recipe_types::SMOKING,
            recipe_types::BLASTING,
            recipe_types::CAMPFIRE_COOKING,
            recipe_types::SMITHING,
            recipe_types::BREWING,
        ] {
            event.recipe_types.push(kind.to_owned());
        }
    }
}

/// Embedded `sunrise-mod.toml` manifest for static built-in registration.
pub const MANIFEST_TOML: &str = include_str!("../sunrise-mod.toml");

/// Hook entry point registered in `sunrise_official::BUILTINS`.
pub fn mod_hooks() -> Box<dyn mod_api::Hooks> {
    Box::new(JeiMod)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyPlugin(&'static str);

    impl JeiPlugin for DummyPlugin {
        fn plugin_uid(&self) -> String {
            self.0.to_owned()
        }
    }

    #[test]
    fn register_plugins_event_preserves_order_and_deduplicates_uid() {
        let mut event = RegisterJeiPluginsEvent::new();
        event.register(Arc::new(DummyPlugin("example:first")));
        event.register(Arc::new(DummyPlugin("example:second")));
        event.register(Arc::new(DummyPlugin("example:first")));
        let uids: Vec<String> = event.plugins().iter().map(|p| p.plugin_uid()).collect();
        assert_eq!(uids, vec!["example:second", "example:first"]);
    }

    #[test]
    fn runtime_singleton_has_stable_address() {
        let a = runtime().instance_addr();
        let b = runtime().instance_addr();
        assert_ne!(a, 0);
        assert_eq!(a, b);
    }
}
