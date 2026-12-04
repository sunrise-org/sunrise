//! The menu pictures the GUI atlas leaves out: the title panorama, the world-preset
//! pictures, and controller glyphs/cursor art drawn on demand through `GuiCanvas::texture`.

/// A texture (`assets/<ns>/textures/...`) drawn on demand outside the shared GUI atlas:
/// the title panorama, the world-preset pictures (except the ones a run-time slot shows),
/// and controller button/cursor art (`textures/gui/controller/`, drawn via `GuiCanvas::texture`
/// only when a controller connects or Controller Settings opens). Only those folders count, so a
/// sprite whose own name holds `presets` (a registered atlas's `gui/atlases/presets/...`) is
/// still stitched.
pub(super) fn menu_picture_only(path: &str) -> bool {
    const SLOT_PICTURES: [&str; 4] = [
        "textures/gui/title/background/panorama_0.png",
        "textures/gui/title/background/panorama_2.png",
        "textures/gui/title/background/panorama_3.png",
        "textures/gui/presets/isles.png",
    ];
    let Some((_, texture)) = path
        .strip_prefix("assets/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    !SLOT_PICTURES.contains(&texture)
        && (texture.starts_with("textures/gui/title/background/")
            || texture.starts_with("textures/gui/presets/")
            || texture.starts_with("textures/gui/controller/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_menu_picture_folders_stay_out_of_the_gui_atlas() {
        for kept_out in [
            "assets/minecraft/textures/gui/title/background/panorama_1.png",
            "assets/minecraft/textures/gui/presets/desert.png",
            "assets/sunrise_controllers/textures/gui/controller/xb_a.png",
            "assets/sunrise/textures/gui/controller/xb_a.png",
            "assets/sunrise_controllers/textures/gui/controller/crosshair_inv.png",
        ] {
            assert!(menu_picture_only(kept_out), "{kept_out}");
        }
        for stitched in [
            "assets/minecraft/textures/gui/title/background/panorama_0.png",
            "assets/minecraft/textures/gui/presets/isles.png",
            "assets/mymod/textures/gui/atlases/presets/mymod/heart.png",
            "assets/mymod/textures/gui/atlases/icons/mymod/title/background/sky.png",
            "assets/minecraft/textures/gui/sprites/icon/presets.png",
        ] {
            assert!(!menu_picture_only(stitched), "{stitched}");
        }
    }
}
