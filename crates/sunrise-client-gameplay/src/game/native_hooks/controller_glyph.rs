use mod_api::ControllerGlyph;
use std::cell::Cell;
use sunrise_client::keybinds;

thread_local! {
    static DISPATCHING: Cell<bool> = const { Cell::new(false) };
}

struct DispatchReset;

impl Drop for DispatchReset {
    fn drop(&mut self) {
        DISPATCHING.with(|dispatching| dispatching.set(false));
    }
}

fn first_valid_glyph(glyphs: Vec<ControllerGlyph>) -> Option<ControllerGlyph> {
    glyphs.into_iter().find(ControllerGlyph::is_valid)
}

fn enter_dispatch() -> Option<DispatchReset> {
    if DISPATCHING.with(Cell::get) {
        None
    } else {
        DISPATCHING.with(|dispatching| dispatching.set(true));
        Some(DispatchReset)
    }
}

impl crate::game::ClientGame<'_> {
    /// `ClientInputClientHost::client_controller_glyph`.
    /// A nested query skips provider dispatch and falls back to the keyboard label.
    pub fn client_controller_glyph(
        &self,
        lp: &crate::game::ClientTurn,
        action: &str,
    ) -> Option<ControllerGlyph> {
        let glyphs = if let Some(_reset) = enter_dispatch() {
            let mut glyphs = Vec::new();
            self.native_controller_glyph(
                lp,
                mod_api::__private::ControllerGlyphCall {
                    action,
                    glyphs: &mut glyphs,
                },
            );
            glyphs
        } else {
            Vec::new()
        };
        if let Some(answer) = first_valid_glyph(
            glyphs
                .into_iter()
                .map(|entry| entry.answer)
                .collect::<Vec<_>>(),
        ) {
            return Some(answer);
        }
        let slot = keybinds::VanillaMappingSlot::by_name(action)?;
        let binding = self.client.settings.keys.binding_at(slot);
        if binding == "key.keyboard.unknown" {
            return None;
        }
        Some(ControllerGlyph::Label(
            keybinds::display_name(binding).plain(),
        ))
    }

    pub(in crate::game) fn native_controller_glyph(
        &self,
        lp: &crate::game::ClientTurn,
        call: mod_api::__private::ControllerGlyphCall<'_>,
    ) {
        self.fire_controller_glyph(lp, call);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mod_api::Identifier;

    #[test]
    fn priority_tie_first_valid_wins() {
        let glyphs = vec![
            ControllerGlyph::Label("a".to_owned()),
            ControllerGlyph::Label("b".to_owned()),
        ];
        assert_eq!(
            first_valid_glyph(glyphs),
            Some(ControllerGlyph::Label("a".to_owned()))
        );
    }

    #[test]
    fn invalid_empty_label_skipped() {
        let glyphs = vec![
            ControllerGlyph::Label(String::new()),
            ControllerGlyph::Label("valid".to_owned()),
        ];
        assert_eq!(
            first_valid_glyph(glyphs),
            Some(ControllerGlyph::Label("valid".to_owned()))
        );
    }

    #[test]
    fn invalid_zero_width_sprite_skipped() {
        let glyphs = vec![
            ControllerGlyph::Sprite {
                sprite: Identifier::parse("minecraft:button/a").unwrap(),
                width: 0,
            },
            ControllerGlyph::Sprite {
                sprite: Identifier::parse("minecraft:button/b").unwrap(),
                width: 18,
            },
        ];
        assert_eq!(
            first_valid_glyph(glyphs),
            Some(ControllerGlyph::Sprite {
                sprite: Identifier::parse("minecraft:button/b").unwrap(),
                width: 18,
            })
        );
    }

    #[test]
    fn empty_answers_selects_none() {
        let glyphs: Vec<ControllerGlyph> = vec![];
        assert_eq!(first_valid_glyph(glyphs), None);
    }

    #[test]
    fn nested_enter_dispatch_none_while_guard_alive() {
        let outer = enter_dispatch();
        assert!(outer.is_some());
        let inner = enter_dispatch();
        assert!(inner.is_none());
        drop(outer);
        let after = enter_dispatch();
        assert!(after.is_some());
    }

    #[test]
    fn nested_enter_dispatch_some_after_drop() {
        let outer = enter_dispatch();
        drop(outer);
        let inner = enter_dispatch();
        assert!(inner.is_some());
    }
}
