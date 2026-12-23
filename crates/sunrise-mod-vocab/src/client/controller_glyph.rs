//! What glyph shows an action, for input prompts.

use crate::Identifier;

/// The glyph a prompt draws for one action: a printed label, or a sprite
/// with the width it shows at, so a prompt can reserve room before drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControllerGlyph {
    /// A printed label on a key, as a keyboard binding shows.
    Label(String),
    /// A sprite in `minecraft:gui`, including a dynamic texture id, shown
    /// `width` GUI pixels wide.
    Sprite {
        /// Sprite id in `minecraft:gui`.
        sprite: Identifier,
        /// Display width in GUI pixels; zero is refused by the host read.
        width: u32,
    },
}

impl ControllerGlyph {
    /// GUI pixels a prompt reserves for this glyph: the sprite width, or
    /// the label's character count as a floor estimate.
    pub fn width(&self) -> u32 {
        match self {
            ControllerGlyph::Label(label) => label.chars().count() as u32,
            ControllerGlyph::Sprite { width, .. } => *width,
        }
    }

    /// Whether the host read may hand this answer out: a nonempty label,
    /// or a sprite with nonzero width.
    pub fn is_valid(&self) -> bool {
        match self {
            ControllerGlyph::Label(label) => !label.is_empty(),
            ControllerGlyph::Sprite { width, .. } => *width > 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_width_counts_characters() {
        let glyph = ControllerGlyph::Label("Jump".to_owned());
        assert_eq!(glyph.width(), 4);
        assert!(glyph.is_valid());
    }

    #[test]
    fn empty_label_is_invalid() {
        let glyph = ControllerGlyph::Label(String::new());
        assert_eq!(glyph.width(), 0);
        assert!(!glyph.is_valid());
    }

    #[test]
    fn sprite_width_and_validity() {
        let glyph = ControllerGlyph::Sprite {
            sprite: Identifier::parse("minecraft:button/a").unwrap(),
            width: 18,
        };
        assert_eq!(glyph.width(), 18);
        assert!(glyph.is_valid());
    }

    #[test]
    fn zero_width_sprite_is_invalid() {
        let glyph = ControllerGlyph::Sprite {
            sprite: Identifier::parse("minecraft:button/a").unwrap(),
            width: 0,
        };
        assert_eq!(glyph.width(), 0);
        assert!(!glyph.is_valid());
    }
}
