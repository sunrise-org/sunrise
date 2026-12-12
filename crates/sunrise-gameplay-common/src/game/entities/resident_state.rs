//! Typed per-family bodies of one level, keyed by the `EntityKey` its `EntityStore` minted.
use super::*;
use sunrise_mod_runtime::attachments::{AttachmentLifetime, HasAttachmentLifetime};
use sunrise_sim::store::{
    barrier::{BarrierActive, StoreBarrier},
    column::SlotColumn,
    family::Family,
    key::EntityKey,
};

macro_rules! level_bodies {
    ($($field:ident: $body:ty => $family:ident,)*) => {
        /// One column per canonical family; the store owns identity, position and bounds.
        #[derive(Default)]
        pub struct LevelBodies {
            $(pub $field: SlotColumn<$body>,)*
        }

        impl LevelBodies {
            /// Drops the body `key` holds in `family`'s column; false when it held none.
            pub fn remove(&mut self, family: Family, key: EntityKey) -> bool {
                match family {
                    $(Family::$family => self.$field.remove(key).is_some(),)*
                }
            }

            #[inline]
            pub fn needs_compact(&self) -> bool {
                false $(|| self.$field.needs_compact())*
            }

            /// Frees vacated slots in every column once the store's barrier allows it.
            pub fn compact(
                &mut self,
                barrier: &StoreBarrier,
            ) -> std::result::Result<usize, BarrierActive> {
                barrier.check_compact()?;
                if !self.needs_compact() {
                    return Ok(0);
                }
                let mut freed = 0;
                $(freed += self.$field.compact(barrier)?;)*
                Ok(freed)
            }

            pub fn clear(&mut self) {
                *self = Self::default();
            }
        }
    };
}

level_bodies! {
    mobs: sunrise_sim::mobs::Mob => Mob,
    items: sunrise_sim::entities::ItemEntity => Item,
    orbs: sunrise_sim::entities::ExperienceOrb => Orb,
    projectiles: sunrise_sim::projectiles::Projectile => Projectile,
    tridents: sunrise_sim::thrown_trident::ThrownTrident => Trident,
    rockets: fireworks::Rocket => Rocket,
    tnts: tnt_common::PrimedTnt => Tnt,
    falling: FallingBlock => Falling,
    boats: boats_common::Boat => Boat,
    carts: minecarts::Minecart => Cart,
    armor_stands: sunrise_sim::entities::ArmorStand => ArmorStand,
    item_frames: sunrise_sim::entities::ItemFrame => ItemFrame,
    paintings: sunrise_sim::entities::Painting => Painting,
    cushions: sunrise_sim::entities::Cushion => Cushion,
    knots: crate::leash_knot::Knot => Knot,
    eyes: end_state::EyeOfEnder => EyeOfEnder,
    hooks: fishing_common::Hook => Hook,
    bolts: lightning_common::Bolt => Bolt,
    crystals: dragon_common::Crystal => Crystal,
    fangs: fangs_common::Fangs => Fangs,
    ominous_spawners: ominous_item_spawner_common::OminousItemSpawner => OminousSpawner,
    clouds: dragon_common::Breath => Cloud,
    dragons: dragon_common::Dragon => Dragon,
    others: commands_common::OtherEntity => Other,
    general: general::GeneralRow => General,
}

impl LevelBodies {
    /// The attachment lifetime slot of the body `key` holds in `family`'s column; none for a kind without one or an empty slot.
    pub fn attachment_lifetime_mut(
        &mut self,
        family: Family,
        key: EntityKey,
    ) -> Option<&mut AttachmentLifetime> {
        match family {
            Family::Mob => Some(self.mobs.get_mut(key)?.attachment_lifetime()),
            Family::Item => Some(self.items.get_mut(key)?.attachment_lifetime()),
            Family::Orb => Some(self.orbs.get_mut(key)?.attachment_lifetime()),
            Family::Projectile => Some(self.projectiles.get_mut(key)?.attachment_lifetime()),
            Family::Trident => Some(self.tridents.get_mut(key)?.attachment_lifetime()),
            Family::Rocket => Some(self.rockets.get_mut(key)?.attachment_lifetime()),
            Family::Tnt => Some(self.tnts.get_mut(key)?.attachment_lifetime()),
            Family::Falling => Some(self.falling.get_mut(key)?.attachment_lifetime()),
            Family::Boat => Some(self.boats.get_mut(key)?.attachment_lifetime()),
            Family::Cart => Some(self.carts.get_mut(key)?.attachment_lifetime()),
            Family::ArmorStand => Some(self.armor_stands.get_mut(key)?.attachment_lifetime()),
            Family::ItemFrame => Some(self.item_frames.get_mut(key)?.attachment_lifetime()),
            Family::Painting => Some(self.paintings.get_mut(key)?.attachment_lifetime()),
            Family::Cushion => Some(self.cushions.get_mut(key)?.attachment_lifetime()),
            Family::Knot => Some(self.knots.get_mut(key)?.attachment_lifetime()),
            Family::EyeOfEnder => Some(self.eyes.get_mut(key)?.attachment_lifetime()),
            Family::Hook => Some(self.hooks.get_mut(key)?.attachment_lifetime()),
            Family::Bolt => Some(self.bolts.get_mut(key)?.attachment_lifetime()),
            Family::Crystal => Some(self.crystals.get_mut(key)?.attachment_lifetime()),
            Family::Fangs => Some(self.fangs.get_mut(key)?.attachment_lifetime()),
            Family::OminousSpawner => {
                Some(self.ominous_spawners.get_mut(key)?.attachment_lifetime())
            }
            Family::Cloud => Some(self.clouds.get_mut(key)?.attachment_lifetime()),
            Family::Dragon => Some(self.dragons.get_mut(key)?.attachment_lifetime()),
            Family::Other => Some(self.others.get_mut(key)?.attachment_lifetime()),
            Family::General => Some(self.general.get_mut(key)?.attachment_lifetime()),
        }
    }
}

pub trait ResidentStateGameExt1<'__sg>: crate::game::SideGame<'__sg> {
    /// `Player.drop(stack, false)`, as `ItemUtils.createFilledResult` drops what no longer fits
    /// in the inventory: thrown from the eyes, with no thrower, statistic or drop hook.
    fn drop_plain(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        stack: ItemStack,
    ) -> Option<u32> {
        self.drop_stack_from_eyes(lp, stack, false)
    }
}
impl<'__sg, G: crate::game::SideGame<'__sg>> ResidentStateGameExt1<'__sg> for G {}
