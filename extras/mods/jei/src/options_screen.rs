//! JEI in-game options screen (`#7474`), opened from both Options -> Mods -> JEI -> Config
//! (`SettingsRegistrar::register_config_screen`) and left-clicking JEI's bottom-right wrench button.

use crate::api::Rect2i;
use crate::config::{LARGEST_MAX_COLUMNS, MIN_MAX_COLUMNS};
use crate::gui::JeiClientState;
use mod_api::{ClientHost, DrawContext, ScreenView, Text};

const COLOR_PANEL_BG: u32 = 0xE6222226;
const COLOR_PANEL_BORDER: u32 = 0xFF55555E;
const COLOR_BUTTON_BG: u32 = 0xCC35353E;
const COLOR_BUTTON_HOVER: u32 = 0xEE4D4D5A;
const COLOR_BUTTON_DISABLED: u32 = 0x8824242A;
const COLOR_TEXT_WHITE: u32 = 0xFFFFFFFF;
const COLOR_TEXT_MUTED: u32 = 0xFFAAAAAA;

/// Clickable action inside JEI's options screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionsAction {
    ToggleOverlays,
    ToggleBookmarks,
    ToggleCheatMode,
    ToggleEditMode,
    ToggleShowHidden,
    ToggleCenterSearch,
    DecMaxColumns,
    IncMaxColumns,
    CycleModSearch,
    CycleTagSearch,
    CycleTooltipSearch,
    CycleColorSearch,
    CycleIdSearch,
    CycleTabSearch,
    Close,
}

/// Draw JEI's options screen centered in the viewport and return clickable button hit-boxes.
pub fn draw_options_screen(
    host: &dyn ClientHost,
    draw: &mut dyn DrawContext,
    screen: &ScreenView<'_>,
    st: &JeiClientState,
) -> Vec<(Rect2i, OptionsAction)> {
    let size = draw.size();
    draw.fill([0.0, 0.0, size[0], size[1]], 0x99000000);

    let panel_w = 340i32.min(size[0] as i32 - 16).max(200);
    let row_h = 18i32;
    let row_gap = 2i32;
    let rows_count = 13i32;
    let header_h = 24i32;
    let footer_h = 26i32;
    let panel_h = header_h + rows_count * (row_h + row_gap) + footer_h + 10;
    let panel_x = ((size[0] as i32 - panel_w) / 2).max(4);
    let panel_y = ((size[1] as i32 - panel_h) / 2).max(4);
    let panel = Rect2i::new(panel_x, panel_y, panel_w, panel_h);

    draw.fill(panel.to_f32(), COLOR_PANEL_BG);
    draw_border(draw, panel, COLOR_PANEL_BORDER);

    let title = host.text_string(&Text::translate("jei.config.client.quickMenu", Vec::new()));
    let title_w = draw.text_width(&title);
    draw.text(
        &title,
        [
            panel.x as f32 + (panel.width as f32 - title_w) * 0.5,
            (panel.y + 7) as f32,
        ],
        COLOR_TEXT_WHITE,
        true,
    );

    let on_str = host.text_string(&Text::translate("options.on", Vec::new()));
    let off_str = host.text_string(&Text::translate("options.off", Vec::new()));
    let bool_label = |v: bool| {
        if v { on_str.clone() } else { off_str.clone() }
    };
    let search_pos_label = host.text_string(&Text::translate(
        if st.config.center_search {
            "jei.config.client.search.centerSearch.centered"
        } else {
            "jei.config.client.search.centerSearch.standard"
        },
        Vec::new(),
    ));
    let mode_label =
        |m: crate::SearchMode| host.text_string(&Text::translate(m.label_key(), Vec::new()));

    let rows: [(&str, String, OptionsAction, bool); 12] = [
        (
            "jei.config.client.ingredientList.overlaysEnabled",
            bool_label(st.overlay_enabled),
            OptionsAction::ToggleOverlays,
            true,
        ),
        (
            "jei.config.client.bookmarkList.bookmarkOverlayEnabled",
            bool_label(st.bookmarks_enabled),
            OptionsAction::ToggleBookmarks,
            true,
        ),
        (
            "jei.config.client.cheating.cheatModeEnabled",
            bool_label(st.cheat_mode),
            OptionsAction::ToggleCheatMode,
            st.cheat_permitted,
        ),
        (
            "jei.config.client.advanced.editModeEnabled",
            bool_label(st.edit_mode),
            OptionsAction::ToggleEditMode,
            true,
        ),
        (
            "jei.config.client.cheating.showHiddenIngredients",
            bool_label(st.config.show_hidden_ingredients),
            OptionsAction::ToggleShowHidden,
            true,
        ),
        (
            "jei.config.client.search.centerSearch",
            search_pos_label,
            OptionsAction::ToggleCenterSearch,
            true,
        ),
        (
            "jei.config.client.search.modNameSearchMode",
            mode_label(st.config.mod_name_search_mode),
            OptionsAction::CycleModSearch,
            true,
        ),
        (
            "jei.config.client.search.tagSearchMode",
            mode_label(st.config.tag_search_mode),
            OptionsAction::CycleTagSearch,
            true,
        ),
        (
            "jei.config.client.search.tooltipSearchMode",
            mode_label(st.config.tooltip_search_mode),
            OptionsAction::CycleTooltipSearch,
            true,
        ),
        (
            "jei.config.client.search.colorSearchMode",
            mode_label(st.config.color_search_mode),
            OptionsAction::CycleColorSearch,
            true,
        ),
        (
            "jei.config.client.search.identifierSearchMode",
            mode_label(st.config.identifier_search_mode),
            OptionsAction::CycleIdSearch,
            true,
        ),
        (
            "jei.config.client.search.creativeTabSearchMode",
            mode_label(st.config.creative_tab_search_mode),
            OptionsAction::CycleTabSearch,
            true,
        ),
    ];

    let [mx, my] = screen.mouse;
    let btn_w = 88i32;
    let mut hits = Vec::with_capacity(16);
    let mut y = panel.y + header_h + 2;

    for (label_key, value_text, action, enabled) in rows {
        let label = host.text_string(&Text::translate(label_key, Vec::new()));
        draw.text(
            &label,
            [(panel.x + 10) as f32, (y + 5) as f32],
            if enabled {
                COLOR_TEXT_WHITE
            } else {
                COLOR_TEXT_MUTED
            },
            true,
        );
        let btn = Rect2i::new(panel.right() - btn_w - 10, y, btn_w, row_h);
        draw_button(draw, btn, &value_text, enabled, btn.contains(mx, my));
        if enabled {
            hits.push((btn, action));
        }
        y += row_h + row_gap;
    }

    // Max columns row (`-` / value / `+`).
    let cols_label = host.text_string(&Text::translate(
        "jei.config.client.ingredientList.maxColumns",
        Vec::new(),
    ));
    draw.text(
        &cols_label,
        [(panel.x + 10) as f32, (y + 5) as f32],
        COLOR_TEXT_WHITE,
        true,
    );
    let dec_btn = Rect2i::new(panel.right() - btn_w - 10, y, 22, row_h);
    let inc_btn = Rect2i::new(panel.right() - 32, y, 22, row_h);
    let can_dec = st.config.max_columns > MIN_MAX_COLUMNS;
    let can_inc = st.config.max_columns < LARGEST_MAX_COLUMNS;
    draw_button(draw, dec_btn, "-", can_dec, dec_btn.contains(mx, my));
    draw_button(draw, inc_btn, "+", can_inc, inc_btn.contains(mx, my));
    let val_str = st.config.max_columns.to_string();
    let vw = draw.text_width(&val_str);
    let mid_x = dec_btn.right() as f32 + ((inc_btn.x - dec_btn.right()) as f32 - vw) * 0.5;
    draw.text(&val_str, [mid_x, (y + 5) as f32], COLOR_TEXT_WHITE, true);
    if can_dec {
        hits.push((dec_btn, OptionsAction::DecMaxColumns));
    }
    if can_inc {
        hits.push((inc_btn, OptionsAction::IncMaxColumns));
    }

    // Done button.
    let done_w = 100i32;
    let done_btn = Rect2i::new(
        panel.x + (panel.width - done_w) / 2,
        panel.bottom() - footer_h + 2,
        done_w,
        20,
    );
    let done_label = host.text_string(&Text::translate("gui.done", Vec::new()));
    draw_button(draw, done_btn, &done_label, true, done_btn.contains(mx, my));
    hits.push((done_btn, OptionsAction::Close));

    hits
}

/// Apply a clicked [`OptionsAction`] to `st`, persisting `config/jei/client.json` when changed.
/// Returns `true` when the options screen should close.
pub fn apply_options_action(st: &mut JeiClientState, action: OptionsAction) -> bool {
    let mut save_config = false;
    let mut need_refilter = false;
    let mut need_relayout = false;

    match action {
        OptionsAction::ToggleOverlays => {
            st.overlay_enabled = !st.overlay_enabled;
            st.config.overlays_enabled = st.overlay_enabled;
            save_config = true;
            need_relayout = true;
        }
        OptionsAction::ToggleBookmarks => {
            st.bookmarks_enabled = !st.bookmarks_enabled;
            need_relayout = true;
        }
        OptionsAction::ToggleCheatMode => {
            if st.cheat_permitted {
                st.cheat_mode = !st.cheat_mode;
            }
        }
        OptionsAction::ToggleEditMode => {
            st.edit_mode = !st.edit_mode;
            need_refilter = true;
        }
        OptionsAction::ToggleShowHidden => {
            st.config.show_hidden_ingredients = !st.config.show_hidden_ingredients;
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::ToggleCenterSearch => {
            st.config.center_search = !st.config.center_search;
            save_config = true;
            need_relayout = true;
        }
        OptionsAction::DecMaxColumns => {
            st.config.max_columns = (st.config.max_columns - 1).max(MIN_MAX_COLUMNS);
            save_config = true;
            need_relayout = true;
        }
        OptionsAction::IncMaxColumns => {
            st.config.max_columns = (st.config.max_columns + 1).min(LARGEST_MAX_COLUMNS);
            save_config = true;
            need_relayout = true;
        }
        OptionsAction::CycleModSearch => {
            st.config.mod_name_search_mode = st.config.mod_name_search_mode.cycle();
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::CycleTagSearch => {
            st.config.tag_search_mode = st.config.tag_search_mode.cycle();
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::CycleTooltipSearch => {
            st.config.tooltip_search_mode = st.config.tooltip_search_mode.cycle();
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::CycleColorSearch => {
            st.config.color_search_mode = st.config.color_search_mode.cycle();
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::CycleIdSearch => {
            st.config.identifier_search_mode = st.config.identifier_search_mode.cycle();
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::CycleTabSearch => {
            st.config.creative_tab_search_mode = st.config.creative_tab_search_mode.cycle();
            save_config = true;
            need_refilter = true;
        }
        OptionsAction::Close => return true,
    }

    if save_config && let Some(path) = &st.config_path {
        let _ = st.config.save_to_file(path);
    }
    if need_relayout {
        st.last_layout_key = None;
    }
    if need_refilter {
        st.refilter();
    }
    false
}

fn draw_button(
    draw: &mut dyn DrawContext,
    rect: Rect2i,
    label: &str,
    enabled: bool,
    hovered: bool,
) {
    let bg = if !enabled {
        COLOR_BUTTON_DISABLED
    } else if hovered {
        COLOR_BUTTON_HOVER
    } else {
        COLOR_BUTTON_BG
    };
    draw.fill(rect.to_f32(), bg);
    draw_border(draw, rect, COLOR_PANEL_BORDER);
    let tw = draw.text_width(label);
    draw.text(
        label,
        [
            rect.x as f32 + (rect.width as f32 - tw) * 0.5,
            rect.y as f32 + (rect.height as f32 - 8.0) * 0.5,
        ],
        if enabled {
            COLOR_TEXT_WHITE
        } else {
            COLOR_TEXT_MUTED
        },
        true,
    );
}

fn draw_border(draw: &mut dyn DrawContext, rect: Rect2i, color: u32) {
    let [x, y, w, h] = rect.to_f32();
    draw.fill([x, y, w, 1.0], color);
    draw.fill([x, y + h - 1.0, w, 1.0], color);
    draw.fill([x, y, 1.0, h], color);
    draw.fill([x + w - 1.0, y, 1.0, h], color);
}
