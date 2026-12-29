//! `LivingEntity.canFreeze`.
use super::{Mob, MobWorld};
use crate::{items::Items, store::base::EntityBase};

/// `LivingEntity.canFreeze`: no worn piece in `#freeze_immune_wearables`, not an
/// `#immune_to_freezing` mob and not on fire.
pub fn can_freeze(m: &Mob, base: &EntityBase, items: Option<&Items>) -> bool {
    // Skeleton.canFreeze still answers false itself, whatever a data pack leaves in the tag.
    if m.species() == super::Species::Skeleton {
        return false;
    }
    // SulfurCube.canFreeze: a cube carrying a block in its body does not freeze.
    if m.species() == super::Species::SulfurCube && crate::mobs::sulfur_cube::has_body(m) {
        return false;
    }
    if m.is_on_fire(base)
        || items.is_some_and(|items| {
            items.entity_type_tags.has_bit(
                m.kind.flags.entity_tag_slot,
                crate::items::EntityTypeTags::IMMUNE_TO_FREEZING,
            )
        })
    {
        return false;
    }
    let immune = items.and_then(|i| i.item_tags.get("minecraft:freeze_immune_wearables"));
    // A wolf's armor (its body slot) is `#freeze_immune_wearables`.
    ![
        m.extra.body_id(),
        m.extra.head_id(),
        m.extra.slot_id(sunrise_items::equipment::CHEST),
        m.extra.slot_id(sunrise_items::equipment::LEGS),
        m.extra.slot_id(sunrise_items::equipment::FEET),
    ]
    .into_iter()
    .flatten()
    .any(|item| immune.is_some_and(|t| t.contains(item)))
}

/// Whether `p`'s head item disguises their gaze from mob `observer`: vanilla's tag test,
/// then a mod's `gaze_disguise` answer (`IItemExtension.isGazeDisguise`).
pub fn gaze_disguised(observer: u32, p: &crate::mobs::PlayerView, w: &MobWorld) -> bool {
    let disguised = wears_gaze_disguise(p.head.as_deref(), w);
    w.mob_hooks.map_or(disguised, |hooks| {
        hooks.gaze_disguise(observer, p, disguised)
    })
}
/// The player's HEAD item belongs to vanilla's gaze disguise tag.
pub fn wears_gaze_disguise(head: Option<&str>, w: &MobWorld) -> bool {
    head.is_some_and(|item| {
        w.items
            .and_then(|items| items.item_tags.get("minecraft:gaze_disguise_equipment"))
            .is_some_and(|tag| tag.contains(item))
    })
}
