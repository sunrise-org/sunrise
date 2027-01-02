//! A server-side roll of `LivingEntity.dropFromLootTable`, collected instead of spawned: for a live entity, or for a kind created and never spawned.

#[cfg(test)]
#[path = "death_loot_tests.rs"]
mod tests;

use crate::game::{
    ServerGame,
    server_side::{
        loot_facts::OffWorldMob,
        loot_rolls::{DamageRoll, EntityAsk, EntityRoll, RollFailure, Subject, kept},
        native_mob_refs::mob_body,
    },
};
use mod_api::{
    DeathLootError, EntityRef, Identifier, LevelRef, LivingRef, LootDamageSource, PlayerRef,
};
use std::num::NonZeroI64;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::{
    commands_common::{CommandsCommonGameExt2 as _, Target},
    native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _,
    native_living_body::NativeLivingBodyGameExt6 as _,
};
use sunrise_items::items::ItemStack;
use sunrise_sim::health::HurtSource;
use sunrise_sim::mobs::drops;
use sunrise_world::attribute_map::ValueKind;

/// THIS_ENTITY's half of a death roll, its table known to exist.
struct DeathRoll {
    this: Subject,
    /// The entity `enchanted_entity_loot` is asked about; none for one that never lived.
    living: Option<LivingRef>,
    table: String,
    seed: Option<NonZeroI64>,
    origin: [f64; 3],
}

impl ServerGame<'_> {
    pub fn entity_roll_death_loot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        table: Option<&Identifier>,
        source: LootDamageSource<'_>,
        last_damage_player: Option<PlayerRef>,
    ) -> Result<Vec<ItemStack>, DeathLootError> {
        if !self.is_logical_server() {
            return Err(DeathLootError::Unavailable);
        }
        let target = self
            .native_entity_target(lp, entity)
            .ok_or(DeathLootError::StaleEntity)?;
        if !target.is_living() {
            return Err(DeathLootError::NotLiving);
        }
        if self.target_level(lp, target) != lp.common.lv.dim() {
            return Err(DeathLootError::StaleEntity);
        }
        let origin = self
            .target_position(lp, target)
            .ok_or(DeathLootError::StaleEntity)?;
        let damage_type = source.damage_type.as_str();
        if self.health_resources.damage.id(damage_type).is_none() {
            return Err(DeathLootError::UnknownDamageType);
        }
        let mob = match target {
            Target::Mob(id) => Some(mob_body(lp, id).ok_or(DeathLootError::StaleEntity)?),
            _ => None,
        };
        let seed = NonZeroI64::new(mob.map_or(0, |m| m.extra.death_table_seed));
        let table = table.map(ToString::to_string).unwrap_or_else(|| match mob {
            Some(m) => drops::mob_loot_table(m),
            None => drops::entity_type_loot_table(&self.target_type(lp, target)),
        });
        if !world_items!(self).has_loot_table(&table) {
            return Err(DeathLootError::UnknownTable);
        }
        let this = self
            .loot_subject(lp, target)
            .ok_or(DeathLootError::StaleEntity)?;
        let roll = DeathRoll {
            this,
            living: Some(LivingRef::new(entity)),
            table,
            seed,
            origin,
        };
        self.roll_death(lp, roll, source, last_damage_player)
    }

    /// `LevelRef::roll_entity_loot`: [`Self::entity_roll_death_loot`] for a `kind` created at `origin` and never spawned.
    pub fn level_roll_entity_loot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        kind: &Identifier,
        table: Option<&Identifier>,
        origin: [f64; 3],
        source: LootDamageSource<'_>,
        last_damage_player: Option<PlayerRef>,
    ) -> Result<Vec<ItemStack>, DeathLootError> {
        if !self.is_logical_server() {
            return Err(DeathLootError::Unavailable);
        }
        if !self.level_handle_current(lp, level) || lp.common.lv.dim().key() != level.dimension() {
            return Err(DeathLootError::StaleEntity);
        }
        let kind = self
            .res
            .mob_types()
            .get(kind.as_str())
            .cloned()
            .ok_or(DeathLootError::UnknownKind)?;
        let damage_type = source.damage_type.as_str();
        if self.health_resources.damage.id(damage_type).is_none() {
            return Err(DeathLootError::UnknownDamageType);
        }
        let table = table.map_or_else(
            || drops::entity_type_loot_table(&kind.id),
            ToString::to_string,
        );
        if !world_items!(self).has_loot_table(&table) {
            return Err(DeathLootError::UnknownTable);
        }
        let [x, y, z] = origin;
        let mob = OffWorldMob::new(kind, Vec3::new(x, y, z), self.world_variants());
        let roll = DeathRoll {
            this: Subject::OffWorld(Box::new(mob)),
            living: None,
            table,
            seed: None,
            origin,
        };
        self.roll_death(lp, roll, source, last_damage_player)
    }

    /// The `ENTITY` roll of `death` with `source` and the credited player resolved.
    fn roll_death(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        death: DeathRoll,
        source: LootDamageSource<'_>,
        last_damage_player: Option<PlayerRef>,
    ) -> Result<Vec<ItemStack>, DeathLootError> {
        let DeathRoll {
            this,
            living,
            table,
            seed,
            origin,
        } = death;
        let damage_type = source.damage_type.as_str();
        let resolve = |handle: Option<EntityRef>| {
            handle
                .map(|e| {
                    self.native_entity_target(lp, e)
                        .ok_or(DeathLootError::StaleEntity)
                })
                .transpose()
        };
        let attacker = resolve(source.causing)?;
        let direct = resolve(source.direct)?;
        let credited = last_damage_player
            .map(|player| -> Result<Target, DeathLootError> {
                let view = self
                    .player_handle_view(lp, player)
                    .ok_or(DeathLootError::StaleEntity)?;
                if self.player_in_turn(view.key()) {
                    view.body()
                        .body
                        .motion()
                        .ok_or(DeathLootError::StaleEntity)?;
                    return Ok(Target::Player);
                }
                let guest = self
                    .player_key_row(view.key())
                    .ok_or(DeathLootError::StaleEntity)?;
                Ok(Target::Guest(guest.conn))
            })
            .transpose()?;

        let subject = |t: Target| self.loot_subject(lp, t).ok_or(DeathLootError::StaleEntity);
        let attacker_subject = attacker.map(subject).transpose()?;
        let direct_subject = if direct == attacker {
            None
        } else {
            direct.map(subject).transpose()?
        };
        let credit = credited
            .map(|t| {
                let luck = self
                    .native_target_attribute(lp, t, "minecraft:luck", ValueKind::Computed)
                    .unwrap_or(0.0) as f32;
                Ok::<_, DeathLootError>((subject(t)?, luck))
            })
            .transpose()?;
        let position = direct.and_then(|t| self.target_position(lp, t));
        let source_pos = position.map(|[x, y, z]| Vec3::new(x, y, z));
        let wire_id = |t: Option<Target>| {
            t.and_then(|t| self.network_entity_id(lp, t))
                .unwrap_or_default()
        };
        let hurt = HurtSource {
            damage_type,
            causing: wire_id(attacker),
            direct: wire_id(direct),
            position,
            direct_type: None,
        };
        let roll = EntityRoll {
            table: &table,
            origin: Some(origin),
            this: Some(&this),
            attacker: attacker_subject.as_ref(),
            direct_attacker: if direct == attacker {
                attacker_subject.as_ref()
            } else {
                direct_subject.as_ref()
            },
            credited: credit.as_ref().map(|(subject, luck)| (subject, *luck)),
            damage: Some(DamageRoll {
                kind: damage_type,
                source_pos,
            }),
            seed,
            ask: living.map(|entity| EntityAsk {
                entity,
                source: &hurt,
                attacker: source.causing,
            }),
            ..EntityRoll::default()
        };
        let stacks = self
            .roll_entity_loot(lp, &roll)
            .map_err(|error| match error {
                RollFailure::UnknownTable => DeathLootError::UnknownTable,
                RollFailure::UnknownDamage => DeathLootError::UnknownDamageType,
                RollFailure::Subject => DeathLootError::StaleEntity,
                other => {
                    log::error!("death loot of {table}: {other}");
                    DeathLootError::Unavailable
                }
            })?;
        Ok(stacks.into_iter().filter(kept).collect())
    }
}
