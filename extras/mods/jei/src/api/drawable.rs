//! JEI drawable helpers and tick timers for recipe categories.
//!
//! Mirrors `mezz.jei.api.helpers.IGuiHelper`, `mezz.jei.api.gui.drawable.{IDrawable, IDrawableStatic,
//! IDrawableAnimated}`, and `mezz.jei.api.gui.ITickTimer` (`mezz.jei.common.util.TickTimer`,
//! `mezz.jei.common.gui.elements.DrawableAnimated`).

use mod_api::DrawContext;

/// Direction from which an animated drawable reveals or hides its texture
/// (`mezz.jei.api.gui.drawable.IDrawableAnimated.StartDirection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartDirection {
    Top,
    Bottom,
    Left,
    Right,
}

impl StartDirection {
    /// Opposite direction (`DrawableAnimated.invert`).
    pub const fn inverted(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Deterministic tick-driven counter matching `mezz.jei.common.util.TickTimer`.
///
/// Counts from `0..=max_value` (or `max_value..=0` when `count_down` is `true`) over
/// `ticks_per_cycle` ticks. Non-positive inputs are clamped to `1` so mod-supplied values never
/// divide by zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TickTimer {
    ticks_per_cycle: u32,
    max_value: u32,
    count_down: bool,
}

impl TickTimer {
    /// Create a tick timer matching `IGuiHelper.createTickTimer(ticksPerCycle, maxValue, countDown)`.
    pub const fn new(ticks_per_cycle: u32, max_value: u32, count_down: bool) -> Self {
        Self {
            ticks_per_cycle: if ticks_per_cycle == 0 {
                1
            } else {
                ticks_per_cycle
            },
            max_value: if max_value == 0 { 1 } else { max_value },
            count_down,
        }
    }

    /// Maximum value reached by this timer (`ITickTimer.getMaxValue`).
    pub const fn max_value(self) -> u32 {
        self.max_value
    }

    /// Cycle length in game ticks.
    pub const fn ticks_per_cycle(self) -> u32 {
        self.ticks_per_cycle
    }

    /// Evaluate the timer at `gui_ticks`, matching `TickTimer.getValue`:
    /// `floor((passed * (max_value + 1)) / ticks_per_cycle)`, inverted when `count_down` is set.
    pub fn value_at_ticks(self, gui_ticks: i32) -> u32 {
        let cycle = i64::from(self.ticks_per_cycle);
        let passed = i64::from(gui_ticks).rem_euclid(cycle) as u64;
        let max_v = u64::from(self.max_value);
        let raw = ((passed * (max_v + 1)) / cycle as u64).min(max_v) as u32;
        if self.count_down {
            self.max_value - raw
        } else {
            raw
        }
    }
}

/// Static GUI drawable backed by a sprite region or a blank placeholder
/// (`mezz.jei.api.gui.drawable.IDrawableStatic`).
#[derive(Clone, Debug, PartialEq)]
pub struct Drawable {
    /// GUI atlas sprite name (`None` for a blank drawable from [`Self::blank`]).
    pub sprite: Option<String>,
    /// Source UV rectangle `[u, v, width, height]` in sprite pixels.
    pub uv: [f32; 4],
    /// Logical width in GUI pixels.
    pub width: i32,
    /// Logical height in GUI pixels.
    pub height: i32,
    /// Optional ARGB tint multiplier.
    pub tint: Option<u32>,
}

impl Drawable {
    /// Create a drawable from a GUI atlas sprite region (`IGuiHelper.createDrawable`).
    pub fn sprite(sprite: impl Into<String>, uv: [f32; 4], width: i32, height: i32) -> Self {
        Self {
            sprite: Some(sprite.into()),
            uv,
            width: width.max(0),
            height: height.max(0),
            tint: None,
        }
    }

    /// Create a drawable whose logical size matches the `[u, v, width, height]` sprite sub-rect.
    pub fn sprite_part(sprite: impl Into<String>, u: f32, v: f32, width: i32, height: i32) -> Self {
        let w = width.max(0);
        let h = height.max(0);
        Self::sprite(sprite, [u, v, w as f32, h as f32], w, h)
    }

    /// Create a blank drawable occupying `(width, height)` without drawing (`IGuiHelper.createBlankDrawable`).
    pub const fn blank(width: i32, height: i32) -> Self {
        Self {
            sprite: None,
            uv: [0.0; 4],
            width: if width < 0 { 0 } else { width },
            height: if height < 0 { 0 } else { height },
            tint: None,
        }
    }

    /// Apply an ARGB tint multiplier when drawing.
    pub const fn with_tint(mut self, tint: u32) -> Self {
        self.tint = Some(tint);
        self
    }

    /// Draw the full drawable at `at` (`[x, y]` in GUI pixels).
    pub fn draw(&self, draw: &mut dyn DrawContext, at: [f32; 2]) {
        self.draw_masked(draw, at, 0, 0, 0, 0);
    }

    /// Draw the drawable clipped by `(mask_top, mask_bottom, mask_left, mask_right)` GUI pixels
    /// (`IDrawableStatic.draw(guiGraphics, xOffset, yOffset, maskTop, maskBottom, maskLeft, maskRight)`).
    pub fn draw_masked(
        &self,
        draw: &mut dyn DrawContext,
        at: [f32; 2],
        mask_top: i32,
        mask_bottom: i32,
        mask_left: i32,
        mask_right: i32,
    ) {
        let Some(sprite) = &self.sprite else {
            return;
        };
        if self.width <= 0 || self.height <= 0 {
            return;
        }
        let ml = mask_left.clamp(0, self.width);
        let mr = mask_right.clamp(0, self.width);
        let mt = mask_top.clamp(0, self.height);
        let mb = mask_bottom.clamp(0, self.height);
        let vis_w = self.width - ml - mr;
        let vis_h = self.height - mt - mb;
        if vis_w <= 0 || vis_h <= 0 {
            return;
        }
        let scale_x = self.uv[2] / self.width as f32;
        let scale_y = self.uv[3] / self.height as f32;
        let src = [
            self.uv[0] + ml as f32 * scale_x,
            self.uv[1] + mt as f32 * scale_y,
            vis_w as f32 * scale_x,
            vis_h as f32 * scale_y,
        ];
        let dst = [
            at[0] + ml as f32,
            at[1] + mt as f32,
            vis_w as f32,
            vis_h as f32,
        ];
        draw.sprite(sprite, src, dst, self.tint);
    }
}

/// Animated drawable revealing or hiding a [`Drawable`] over time
/// (`mezz.jei.common.gui.elements.DrawableAnimated`).
#[derive(Clone, Debug, PartialEq)]
pub struct AnimatedDrawable {
    drawable: Drawable,
    timer: TickTimer,
    start_direction: StartDirection,
}

impl AnimatedDrawable {
    /// Create an animated drawable matching `IGuiHelper.createAnimatedDrawable(drawable, ticksPerCycle, startDirection, inverted)`.
    pub fn new(
        drawable: Drawable,
        ticks_per_cycle: u32,
        start_direction: StartDirection,
        inverted: bool,
    ) -> Self {
        let effective_dir = if inverted {
            start_direction.inverted()
        } else {
            start_direction
        };
        let max_value = match effective_dir {
            StartDirection::Top | StartDirection::Bottom => drawable.height.max(1) as u32,
            StartDirection::Left | StartDirection::Right => drawable.width.max(1) as u32,
        };
        Self {
            drawable,
            timer: TickTimer::new(ticks_per_cycle, max_value, !inverted),
            start_direction: effective_dir,
        }
    }

    /// Create an animated drawable driven by an explicit [`TickTimer`]
    /// (`IGuiHelper.createAnimatedDrawable(drawable, tickTimer, startDirection)`).
    pub const fn with_timer(
        drawable: Drawable,
        timer: TickTimer,
        start_direction: StartDirection,
    ) -> Self {
        Self {
            drawable,
            timer,
            start_direction,
        }
    }

    /// Logical width in GUI pixels.
    pub const fn width(&self) -> i32 {
        self.drawable.width
    }

    /// Logical height in GUI pixels.
    pub const fn height(&self) -> i32 {
        self.drawable.height
    }

    /// Draw the animated frame for `gui_ticks` at `at`.
    pub fn draw(&self, draw: &mut dyn DrawContext, at: [f32; 2], gui_ticks: i32) {
        let mask = self.timer.value_at_ticks(gui_ticks) as i32;
        let (mut mt, mut mb, mut ml, mut mr) = (0, 0, 0, 0);
        match self.start_direction {
            StartDirection::Top => mb = mask,
            StartDirection::Bottom => mt = mask,
            StartDirection::Left => mr = mask,
            StartDirection::Right => ml = mask,
        }
        self.drawable.draw_masked(draw, at, mt, mb, ml, mr);
    }
}

/// Convenience helper drawing `drawable` animated at `gui_ticks` without constructing an
/// [`AnimatedDrawable`] beforehand (`IGuiHelper.createAnimatedDrawable`).
pub fn draw_animated(
    draw: &mut dyn DrawContext,
    drawable: &Drawable,
    at: [f32; 2],
    gui_ticks: i32,
    ticks_per_cycle: u32,
    start: StartDirection,
    inverted: bool,
) {
    let anim = AnimatedDrawable::new(drawable.clone(), ticks_per_cycle, start, inverted);
    anim.draw(draw, at, gui_ticks);
}

const COLOR_SLOT_BG: u32 = 0x803B3B42;
const COLOR_SLOT_OUTPUT_BG: u32 = 0x994A422B;
const COLOR_SLOT_BORDER: u32 = 0xFF55555E;
const COLOR_ARROW_EMPTY: u32 = 0xFF666670;
const COLOR_ARROW_FILLED: u32 = 0xFFFFFFFF;
const COLOR_FLAME_EMPTY: u32 = 0xFF55555E;
const COLOR_FLAME_FILLED: u32 = 0xFFFF8C1A;
const COLOR_PLUS_SIGN: u32 = 0xFFAAAAAA;

/// Draw a standard 18x18 recessed recipe slot (`IGuiHelper.getSlotDrawable`).
pub fn draw_slot(draw: &mut dyn DrawContext, at: [f32; 2]) {
    draw_bordered_box(draw, at, 18.0, 18.0, COLOR_SLOT_BG, COLOR_SLOT_BORDER);
}

/// Draw a standard 26x26 large output slot (`IGuiHelper.getOutputSlot`).
pub fn draw_output_slot(draw: &mut dyn DrawContext, at: [f32; 2]) {
    draw_bordered_box(
        draw,
        at,
        26.0,
        26.0,
        COLOR_SLOT_OUTPUT_BG,
        COLOR_SLOT_BORDER,
    );
}

/// Draw a 24x17 recipe progress arrow at `at` (`IGuiHelper.getRecipeArrow` /
/// `createAnimatedRecipeArrow`).
///
/// When `progress` is `Some(p)` (`0.0..=1.0`), fills the arrow left-to-right up to `p`.
pub fn draw_recipe_arrow(draw: &mut dyn DrawContext, at: [f32; 2], progress: Option<f32>) {
    // Try vanilla furnace progress sprite first; fall back to crisp geometric arrow so custom
    // categories work even when no furnace sprite is bound.
    let [x, y] = at;
    // Empty arrow shaft + head (24x17).
    draw.fill([x, y + 6.0, 15.0, 5.0], COLOR_ARROW_EMPTY);
    draw.fill([x + 15.0, y + 2.0, 2.0, 13.0], COLOR_ARROW_EMPTY);
    draw.fill([x + 17.0, y + 4.0, 2.0, 9.0], COLOR_ARROW_EMPTY);
    draw.fill([x + 19.0, y + 6.0, 2.0, 5.0], COLOR_ARROW_EMPTY);
    draw.fill([x + 21.0, y + 7.0, 2.0, 3.0], COLOR_ARROW_EMPTY);

    if let Some(p) = progress {
        let clamped = if p.is_nan() { 0.0 } else { p.clamp(0.0, 1.0) };
        let fill_w = (23.0 * clamped).round();
        if fill_w > 0.0 {
            let shaft_w = fill_w.min(15.0);
            draw.fill([x, y + 6.0, shaft_w, 5.0], COLOR_ARROW_FILLED);
            if fill_w > 15.0 {
                let w = (fill_w - 15.0).min(2.0);
                draw.fill([x + 15.0, y + 2.0, w, 13.0], COLOR_ARROW_FILLED);
            }
            if fill_w > 17.0 {
                let w = (fill_w - 17.0).min(2.0);
                draw.fill([x + 17.0, y + 4.0, w, 9.0], COLOR_ARROW_FILLED);
            }
            if fill_w > 19.0 {
                let w = (fill_w - 19.0).min(2.0);
                draw.fill([x + 19.0, y + 6.0, w, 5.0], COLOR_ARROW_FILLED);
            }
            if fill_w > 21.0 {
                let w = (fill_w - 21.0).min(2.0);
                draw.fill([x + 21.0, y + 7.0, w, 3.0], COLOR_ARROW_FILLED);
            }
        }
    }
}

/// Draw a 14x14 furnace flame at `at` (`IGuiHelper.getRecipeFlameEmpty` / `getRecipeFlameFilled` /
/// `createAnimatedRecipeFlame`), burning down from the top as `burn_left` goes from `1.0` to `0.0`.
pub fn draw_flame(draw: &mut dyn DrawContext, at: [f32; 2], burn_left: f32) {
    let [x, y] = at;
    // Empty flame silhouette (14x14).
    draw.fill([x + 2.0, y + 8.0, 10.0, 5.0], COLOR_FLAME_EMPTY);
    draw.fill([x + 3.0, y + 5.0, 8.0, 3.0], COLOR_FLAME_EMPTY);
    draw.fill([x + 5.0, y + 2.0, 4.0, 3.0], COLOR_FLAME_EMPTY);
    draw.fill([x + 6.0, y + 1.0, 2.0, 1.0], COLOR_FLAME_EMPTY);

    let clamped = if burn_left.is_nan() {
        0.0
    } else {
        burn_left.clamp(0.0, 1.0)
    };
    let lit_h = (12.0 * clamped).round();
    if lit_h <= 0.0 {
        return;
    }
    let bottom = y + 13.0;
    let clip_top = bottom - lit_h;
    for (rx, ry, rw, rh) in [
        (x + 2.0, y + 8.0, 10.0, 5.0),
        (x + 3.0, y + 5.0, 8.0, 3.0),
        (x + 5.0, y + 2.0, 4.0, 3.0),
        (x + 6.0, y + 1.0, 2.0, 1.0),
    ] {
        let top = ry.max(clip_top);
        let h = (ry + rh) - top;
        if h > 0.0 {
            draw.fill([rx, top, rw, h], COLOR_FLAME_FILLED);
        }
    }
}

/// Draw a 13x13 grey plus sign at `at` (`IGuiHelper.getRecipePlusSign`).
pub fn draw_plus_sign(draw: &mut dyn DrawContext, at: [f32; 2]) {
    let [x, y] = at;
    draw.fill([x + 5.0, y + 1.0, 3.0, 11.0], COLOR_PLUS_SIGN);
    draw.fill([x + 1.0, y + 5.0, 11.0, 3.0], COLOR_PLUS_SIGN);
}

fn draw_bordered_box(
    draw: &mut dyn DrawContext,
    at: [f32; 2],
    w: f32,
    h: f32,
    bg: u32,
    border: u32,
) {
    let [x, y] = at;
    draw.fill([x, y, w, h], bg);
    draw.fill([x, y, w, 1.0], border);
    draw.fill([x, y + h - 1.0, w, 1.0], border);
    draw.fill([x, y, 1.0, h], border);
    draw.fill([x + w - 1.0, y, 1.0, h], border);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingDraw {
        sprites: Vec<(String, [f32; 4], [f32; 4], Option<u32>)>,
        fills: Vec<([f32; 4], u32)>,
    }

    impl DrawContext for RecordingDraw {
        fn size(&self) -> [f32; 2] {
            [640.0, 360.0]
        }
        fn fill(&mut self, rect: [f32; 4], color: u32) {
            self.fills.push((rect, color));
        }
        fn sprite(&mut self, name: &str, src: [f32; 4], dst: [f32; 4], tint: Option<u32>) -> bool {
            self.sprites.push((name.to_owned(), src, dst, tint));
            true
        }
        fn text(&mut self, _: &str, _: [f32; 2], _: u32, _: bool) {}
        fn text_width(&self, _: &str) -> f32 {
            0.0
        }
        fn item(&mut self, _: mod_api::ItemKey, _: [f32; 2], _: f32) -> bool {
            true
        }
        fn fluid(&mut self, _: &str, _: [f32; 2], _: f32) {}
    }

    #[test]
    fn tick_timer_matches_jei_cycle_and_countdown_and_clamps_zero() {
        let up = TickTimer::new(20, 10, false);
        assert_eq!(up.value_at_ticks(0), 0);
        assert_eq!(up.value_at_ticks(10), 5);
        assert_eq!(up.value_at_ticks(19), 10);
        assert_eq!(up.value_at_ticks(20), 0);

        let down = TickTimer::new(20, 10, true);
        assert_eq!(down.value_at_ticks(0), 10);
        assert_eq!(down.value_at_ticks(19), 0);

        // Zero inputs never divide by zero or panic.
        let safe = TickTimer::new(0, 0, false);
        assert_eq!(safe.ticks_per_cycle(), 1);
        assert_eq!(safe.max_value(), 1);
        assert_eq!(safe.value_at_ticks(-5), 0);
    }

    #[test]
    fn animated_drawable_reveals_left_to_right_and_inverted_hides_top_to_bottom() {
        let sprite = Drawable::sprite_part("mymod:arrow", 0.0, 0.0, 24, 16);
        let mut d0 = RecordingDraw::default();
        draw_animated(
            &mut d0,
            &sprite,
            [10.0, 20.0],
            0,
            24,
            StartDirection::Left,
            false,
        );
        // At tick 0 with count_down=true, mask_right == 24 -> visible width 0 -> no draw.
        assert!(d0.sprites.is_empty());

        let mut d_mid = RecordingDraw::default();
        draw_animated(
            &mut d_mid,
            &sprite,
            [10.0, 20.0],
            12,
            24,
            StartDirection::Left,
            false,
        );
        assert_eq!(d_mid.sprites.len(), 1);
        let (_, src, dst, _) = &d_mid.sprites[0];
        assert_eq!(dst[0], 10.0);
        assert_eq!(dst[1], 20.0);
        assert!(dst[2] >= 12.0 && dst[2] <= 13.0);
        assert_eq!(src[2], dst[2]);

        // Inverted flame burning down from Top -> starts full at tick 0, shrinks from top.
        let flame = Drawable::sprite_part("mymod:flame", 0.0, 0.0, 14, 14);
        let mut f0 = RecordingDraw::default();
        draw_animated(
            &mut f0,
            &flame,
            [5.0, 5.0],
            0,
            14,
            StartDirection::Top,
            true,
        );
        assert_eq!(f0.sprites.len(), 1);
        assert_eq!(f0.sprites[0].2, [5.0, 5.0, 14.0, 14.0]);

        let mut f_half = RecordingDraw::default();
        draw_animated(
            &mut f_half,
            &flame,
            [5.0, 5.0],
            7,
            14,
            StartDirection::Top,
            true,
        );
        assert_eq!(f_half.sprites.len(), 1);
        assert!(f_half.sprites[0].2[1] > 5.0, "top edge should move down");
        assert!(f_half.sprites[0].2[3] < 14.0, "height should shrink");
    }

    #[test]
    fn recipe_arrow_and_flame_handle_nan_and_bounds() {
        let mut d = RecordingDraw::default();
        draw_recipe_arrow(&mut d, [0.0, 0.0], None);
        let empty_fills = d.fills.len();
        draw_recipe_arrow(&mut d, [0.0, 0.0], Some(f32::NAN));
        assert_eq!(d.fills.len(), empty_fills * 2);
        draw_recipe_arrow(&mut d, [0.0, 0.0], Some(1.0));
        assert!(d.fills.len() > empty_fills * 3);

        let before_flame = d.fills.len();
        draw_flame(&mut d, [0.0, 0.0], f32::NAN);
        let empty_flame = d.fills.len() - before_flame;
        draw_flame(&mut d, [0.0, 0.0], 0.5);
        assert!(d.fills.len() - before_flame > empty_flame * 2);
    }
}
