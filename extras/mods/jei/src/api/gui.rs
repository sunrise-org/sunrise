//! JEI GUI handler traits (`IGuiContainerHandler`, `IGlobalGuiHandler`, `IGhostIngredientHandler`,
//! `IGuiClickableArea`, `Rect2i`).

use super::ingredient::TypedIngredient;
use super::recipe::RecipeTypeId;
use mod_api::{ClientHost, ScreenView};

/// Integer rectangle in GUI pixels (`net.minecraft.client.renderer.Rect2i` / `ImmutableRect2i`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect2i {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect2i {
    /// Construct a rectangle at `(x, y)` with `(width, height)`.
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Empty zero-sized rectangle.
    pub const EMPTY: Self = Self::new(0, 0, 0, 0);

    /// Convert from `[x, y, width, height]` float GUI bounds.
    pub fn from_f32(rect: [f32; 4]) -> Self {
        Self {
            x: rect[0].floor() as i32,
            y: rect[1].floor() as i32,
            width: rect[2].ceil().max(0.0) as i32,
            height: rect[3].ceil().max(0.0) as i32,
        }
    }

    /// Convert to `[x, y, width, height]` float GUI bounds.
    pub fn to_f32(self) -> [f32; 4] {
        [
            self.x as f32,
            self.y as f32,
            self.width as f32,
            self.height as f32,
        ]
    }

    /// True if width or height is non-positive.
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    /// Right edge (`x + width`).
    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    /// Whether point `(px, py)` lies inside `[x, x + width) x [y, y + height)`.
    pub fn contains(self, px: f32, py: f32) -> bool {
        !self.is_empty()
            && px >= self.x as f32
            && px < self.right() as f32
            && py >= self.y as f32
            && py < self.bottom() as f32
    }

    /// Whether two non-empty rectangles overlap.
    pub const fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }
}

/// Clickable region inside a container screen that opens one or more JEI recipe categories
/// (`IGuiClickableArea`), e.g. clicking the arrow in a Furnace opens Smelting recipes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickableArea {
    /// Area in GUI-relative coordinates (relative to `screen.rect[0..2]`).
    pub area: Rect2i,
    /// Recipe categories opened when clicked.
    pub recipe_types: Vec<RecipeTypeId>,
}

impl ClickableArea {
    /// Create a clickable area opening `recipe_types`.
    pub fn new(area: Rect2i, recipe_types: Vec<RecipeTypeId>) -> Self {
        Self { area, recipe_types }
    }
}

/// Plugin handler customizing how JEI interacts with a container screen (`IGuiContainerHandler`).
pub trait GuiContainerHandler: Send + Sync {
    /// Return extra exclusion rectangles (in absolute GUI pixels) that JEI should avoid drawing over.
    fn extra_areas(&self, _screen: &ScreenView<'_>) -> Vec<Rect2i> {
        Vec::new()
    }

    /// Return clickable areas (relative to `screen.rect` top-left) that open JEI recipe categories.
    fn clickable_areas(
        &self,
        _screen: &ScreenView<'_>,
        _gui_mouse: [f32; 2],
    ) -> Vec<ClickableArea> {
        Vec::new()
    }

    /// Return a custom ingredient under the mouse (e.g. a fluid tank in a machine GUI).
    fn ingredient_under_mouse(
        &self,
        _screen: &ScreenView<'_>,
        _mouse: [f32; 2],
    ) -> Option<TypedIngredient> {
        None
    }
}

/// Global GUI handler consulted on every screen where the JEI overlay draws
/// (`mezz.jei.api.gui.handlers.IGlobalGuiHandler`).
///
/// Use this for HUD panels, side tabs, or overlays that appear across all container screens rather
/// than belonging to a single menu ID.
pub trait GlobalGuiHandler: Send + Sync {
    /// Return extra exclusion rectangles (in absolute GUI pixels) that JEI should avoid drawing over.
    fn extra_areas(&self, _screen: &ScreenView<'_>) -> Vec<Rect2i> {
        Vec::new()
    }

    /// Return a clickable ingredient under the mouse on any screen (`getClickableIngredientUnderMouse`).
    fn ingredient_under_mouse(
        &self,
        _screen: &ScreenView<'_>,
        _mouse: [f32; 2],
    ) -> Option<TypedIngredient> {
        None
    }
}

/// Drop target returned by a [`GhostIngredientHandler`] (`IGhostIngredientHandler.Target`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GhostTarget {
    /// Drop area in absolute GUI pixels.
    pub area: Rect2i,
    /// Handler-defined target identifier passed back to [`GhostIngredientHandler::accept`].
    pub id: u32,
}

impl GhostTarget {
    /// Create a ghost drop target covering `area` with handler-defined `id`.
    pub const fn new(area: Rect2i, id: u32) -> Self {
        Self { area, id }
    }
}

/// Plugin handler accepting ingredients dragged from JEI's list onto ghost/filter slots
/// (`mezz.jei.api.gui.handlers.IGhostIngredientHandler`).
pub trait GhostIngredientHandler: Send + Sync {
    /// Return the targets on `screen` that can accept `ingredient`.
    ///
    /// Called with `do_start == true` when the player begins dragging `ingredient`.
    fn targets(
        &self,
        screen: &ScreenView<'_>,
        ingredient: &TypedIngredient,
        do_start: bool,
    ) -> Vec<GhostTarget>;

    /// Called once when the player drops `ingredient` onto target `id`.
    fn accept(&self, host: &mut dyn ClientHost, id: u32, ingredient: &TypedIngredient);

    /// Called when a drag finishes (whether accepted or cancelled).
    fn on_complete(&self) {}

    /// Whether JEI should draw target highlights while dragging (default `true`).
    fn should_highlight_targets(&self) -> bool {
        true
    }

    /// Called on Shift-click quick-move over a JEI ingredient (`IGhostIngredientHandler.quickMove`).
    /// Return `true` if handled so later handlers are skipped.
    fn quick_move(
        &self,
        _host: &mut dyn ClientHost,
        _screen: &ScreenView<'_>,
        _ingredient: &TypedIngredient,
    ) -> bool {
        false
    }
}
