//! Entity loot rolls: the level random lent for one roll over the server's loot operands.

use super::commands::Target;
use crate::game::ServerGame;
use crate::game::loot_facts::{
    OwnedPlayerReads, OwnedPlayerSnapshot, StoreEntityReads, level_id_for_loan, loot_operands,
};
use crate::game::server_side::{ServerTurn, level_loan::LevelLoanScope, players::PlayerKey};
use mod_api::EntityId;
use std::num::NonZeroI64;
use sunrise_core::geometry::Vec3;
use sunrise_core::identifier::Identifier;
use sunrise_game_data::tags::TagGeneration;
use sunrise_gameplay_common::game::scoreboard_common::ScoreState;
use sunrise_items::items::ItemStack;
use sunrise_level::world::loan::RandomLoan;
use sunrise_sim::store::key::EntityKey;
use sunrise_world::loot::access::{
    DamageFacts, LootEntityFacts, LootError, LootFacts, LootOps, LootParam, LootStreams, ParamSet,
};
use sunrise_world::loot::{LootToolAccess, eval};

/// One loot-context entity, resolved before the roll borrows the game.
pub(in crate::game) enum Subject {
    Store { key: EntityKey, baby: bool },
    Player(OwnedPlayerSnapshot),
}

/// A `Subject` paired with the live level reads its facts answer from.
pub(in crate::game) enum SubjectReads<'a> {
    Store(StoreEntityReads<'a>),
    Player(OwnedPlayerReads<'a>),
}

impl SubjectReads<'_> {
    pub(in crate::game) fn facts(&self) -> LootEntityFacts<'_> {
        match self {
            Self::Store(reads) => reads.facts(),
            Self::Player(reads) => reads.facts(),
        }
    }
}

impl Subject {
    /// None for a store entity that is gone or whose type has no registry row.
    pub(in crate::game) fn reads<'a>(
        &'a self,
        lp: &'a ServerTurn,
        tags: &TagGeneration,
        scores: &'a ScoreState,
    ) -> Option<SubjectReads<'a>> {
        match self {
            Self::Store { key, baby } => {
                StoreEntityReads::new(lp.common.lv.store.view(), *key, tags, scores, *baby)
                    .map(SubjectReads::Store)
            }
            Self::Player(snapshot) => Some(SubjectReads::Player(snapshot.reads(scores))),
        }
    }
}

fn project<'a>(
    subject: Option<&'a Subject>,
    lp: &'a ServerTurn,
    tags: &TagGeneration,
    scores: &'a ScoreState,
) -> Result<Option<SubjectReads<'a>>, RollFailure> {
    subject
        .map(|subject| subject.reads(lp, tags, scores).ok_or(RollFailure::Subject))
        .transpose()
}

/// `LootContextParams.DAMAGE_SOURCE`: its type and where it struck from.
pub(in crate::game) struct DamageRoll<'a> {
    pub kind: &'a str,
    pub source_pos: Option<Vec3>,
}

/// One roll of a table with the context an entity's loot reads; each present field joins the parameter set.
#[derive(Default)]
pub(in crate::game) struct EntityRoll<'a> {
    pub table: &'a str,
    pub origin: Option<[f64; 3]>,
    pub tool: Option<&'a ItemStack>,
    pub this: Option<&'a Subject>,
    pub attacker: Option<&'a Subject>,
    pub direct_attacker: Option<&'a Subject>,
    /// `LAST_DAMAGE_PLAYER` with the luck it brings.
    pub credited: Option<(&'a Subject, f32)>,
    pub damage: Option<DamageRoll<'a>>,
    pub seed: Option<NonZeroI64>,
}

/// Why a roll produced no stacks.
#[derive(Debug)]
pub(in crate::game) enum RollFailure {
    NotLoaded,
    NoTables,
    UnknownTable,
    UnknownDamage,
    Subject,
    Loan(String),
    Loot(LootError),
}

impl std::fmt::Display for RollFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLoaded => f.write_str("the level is not loaded"),
            Self::NoTables => f.write_str("the world's loot tables are not loaded"),
            Self::UnknownTable => f.write_str("the loot table does not exist"),
            Self::UnknownDamage => f.write_str("the damage type has no registry row"),
            Self::Subject => f.write_str("a loot entity is stale or has no registry row"),
            Self::Loan(error) => write!(f, "the level random was not lent cleanly: {error}"),
            Self::Loot(error) => write!(f, "{error}"),
        }
    }
}

/// A stack a roll keeps when its caller drops empties.
pub(in crate::game) fn kept(stack: &ItemStack) -> bool {
    stack.count > 0 && &*stack.item != "minecraft:air"
}

/// `/loot ... kill`'s roll (`LootCommand.dropKillLoot`).
pub(in crate::game) struct KillRoll<'a> {
    pub(in crate::game) table: &'a str,
    pub(in crate::game) target: Target,
    /// `LootContextParams.ATTACKING_ENTITY`: the command's source.
    pub(in crate::game) killer: Option<Target>,
    /// `LootContextParams.LAST_DAMAGE_PLAYER` is set.
    pub(in crate::game) by_player: bool,
    pub(in crate::game) held: Option<&'a ItemStack>,
    pub(in crate::game) keep_empty: bool,
}

fn roll_on_loan(
    game: &mut ServerGame<'_>,
    lp: &ServerTurn,
    loan: &mut RandomLoan,
    roll: &EntityRoll<'_>,
) -> Result<Vec<ItemStack>, RollFailure> {
    let mut operands = loot_operands(game, lp).ok_or(RollFailure::NoTables)?;
    let (items, tags, scores) = (operands.items, operands.tags, operands.scores());
    let generation = items.loot_generation();
    let table = Identifier::parse(roll.table)
        .ok()
        .and_then(|id| generation.table_id(&id))
        .ok_or(RollFailure::UnknownTable)?;
    let this = project(roll.this, lp, tags, scores)?;
    let attacker = project(roll.attacker, lp, tags, scores)?;
    let direct = project(roll.direct_attacker, lp, tags, scores)?;
    let credited = project(roll.credited.map(|(subject, _)| subject), lp, tags, scores)?;
    let damage = roll
        .damage
        .as_ref()
        .map(|damage| -> Result<DamageFacts<'_>, RollFailure> {
            let row = tags
                .damage_row_of(damage.kind)
                .ok_or(RollFailure::UnknownDamage)?;
            Ok(DamageFacts {
                row,
                direct: direct.as_ref().map(SubjectReads::facts),
                causing: attacker.as_ref().map(SubjectReads::facts),
                source_pos: damage.source_pos,
            })
        })
        .transpose()?;
    let set = [
        (roll.origin.is_some(), LootParam::Origin),
        (this.is_some(), LootParam::ThisEntity),
        (roll.tool.is_some(), LootParam::Tool),
        (credited.is_some(), LootParam::LastDamagePlayer),
        (damage.is_some(), LootParam::DamageSource),
        (attacker.is_some(), LootParam::AttackingEntity),
        (direct.is_some(), LootParam::DirectAttackingEntity),
    ]
    .into_iter()
    .filter(|(present, _)| *present)
    .fold(ParamSet::default(), |set, (_, param)| set.with(param));
    let facts = LootFacts {
        set,
        origin: roll.origin.map(|[x, y, z]| Vec3::new(x, y, z)),
        this: this.as_ref().map(SubjectReads::facts),
        interacting: None,
        attacker: attacker.as_ref().map(SubjectReads::facts),
        direct_attacker: direct.as_ref().map(SubjectReads::facts),
        last_damage_player: credited.as_ref().map(SubjectReads::facts),
        damage,
        tool: roll.tool.map(|tool| tool as &dyn LootToolAccess),
        explosion_radius: None,
        block: None,
        enchantment_level: None,
        luck: roll.credited.map_or(0.0, |(_, luck)| luck),
    };
    let (reads, mut pool, mut effects, caps) = operands.split();
    let streams = match roll.seed {
        Some(seed) => LootStreams::Seeded(seed),
        None => LootStreams::Level {
            level: &mut loan.random,
            sequences: &mut pool,
        },
    };
    eval::roll_root(
        generation,
        table,
        streams,
        LootOps {
            facts: &facts,
            reads: &reads,
            items: &caps,
            dynamic: None,
            effects: &mut effects,
        },
    )
    .map(|rolled| rolled.stacks)
    .map_err(RollFailure::Loot)
}

impl ServerGame<'_> {
    /// `target` as a loot-context entity: a player's snapshot, else a store entity's key; None for a stale or unprojectable one.
    pub(in crate::game) fn loot_subject(&self, lp: &ServerTurn, target: Target) -> Option<Subject> {
        match target {
            Target::Player => self.player_loot_subject(lp, self.server.players.actor()?),
            Target::Guest(conn) => {
                let key = self.server.lan.as_ref()?.hub.guest(conn)?.player;
                self.player_loot_subject(lp, key)
            }
            other => {
                let id = u32::try_from(self.network_entity_id(lp, other)?).ok()?;
                let key = lp.common.lv.store.by_id(EntityId::new(id)?)?.entity_key()?;
                let baby = matches!(other, Target::Mob(_))
                    && lp
                        .common
                        .lv
                        .bodies
                        .mobs
                        .get(key)
                        .is_some_and(|m| m.is_baby());
                Some(Subject::Store { key, baby })
            }
        }
    }

    /// The loot facts of the player record `key`, copied so the roll may borrow the game mutably.
    pub(in crate::game) fn player_loot_subject(
        &self,
        lp: &ServerTurn,
        key: PlayerKey,
    ) -> Option<Subject> {
        let players = &self.server.players;
        let name = match players.identity(key) {
            Some(identity) => &*identity.name,
            None => players
                .actor_name()
                .filter(|_| players.actor() == Some(key))?,
        };
        let tags = self.server.world_tables.0.as_ref()?.tag_generation();
        let view = self.view_player(lp, key).ok()?;
        OwnedPlayerSnapshot::from_view(&view, tags, name).map(Subject::Player)
    }

    /// `LootTable.getRandomItems` of `roll.table`, on the level random lent for it, the table's sequence or the roll's seed.
    pub(in crate::game) fn roll_entity_loot(
        &mut self,
        lp: &mut ServerTurn,
        roll: &EntityRoll<'_>,
    ) -> Result<Vec<ItemStack>, RollFailure> {
        let level = level_id_for_loan(self, lp).ok_or(RollFailure::NotLoaded)?;
        let mut scope = LevelLoanScope::<RandomLoan>::open(&mut *self, lp, level)
            .map_err(|error| RollFailure::Loan(format!("{error:?}")))?;
        let rolled = scope.run(|game, lp, loan| roll_on_loan(game, &*lp, loan, roll));
        let settled = scope.finish();
        settled.map_err(|fault| RollFailure::Loan(format!("{fault:?}")))?;
        rolled.map_err(|fault| RollFailure::Loan(format!("{fault:?}")))?
    }

    /// The drops of `/loot ... kill`: the damage is `magic()`, as vanilla's, whose source names nobody, so the attacker is the command's.
    pub(in crate::game::server_side) fn roll_kill_loot(
        &mut self,
        lp: &mut ServerTurn,
        kill: KillRoll<'_>,
    ) -> Vec<ItemStack> {
        let KillRoll {
            table,
            target,
            killer,
            by_player,
            held,
            keep_empty,
        } = kill;
        let this = self.loot_subject(lp, target);
        let attacker = killer.and_then(|killer| self.loot_subject(lp, killer));
        let credited = attacker.as_ref().filter(|_| by_player).map(|p| (p, 0.0));
        let roll = EntityRoll {
            table,
            tool: held,
            this: this.as_ref(),
            attacker: attacker.as_ref(),
            credited,
            damage: Some(DamageRoll {
                kind: "minecraft:magic",
                source_pos: None,
            }),
            ..EntityRoll::default()
        };
        match self.roll_entity_loot(lp, &roll) {
            Ok(mut stacks) => {
                if !keep_empty {
                    stacks.retain(kept);
                }
                stacks
            }
            Err(error) => {
                log::error!("loot kill of {table}: {error}");
                Vec::new()
            }
        }
    }

    /// One roll of `table` with `origin`, `held` as TOOL and `this` as THIS_ENTITY when given; None for a missing table or a `this` that names nothing.
    pub(in crate::game::server_side) fn roll_table_at(
        &mut self,
        lp: &mut ServerTurn,
        table: &str,
        origin: Option<[f64; 3]>,
        held: Option<&ItemStack>,
        this: Option<Target>,
    ) -> Option<Vec<ItemStack>> {
        let this = match this {
            Some(target) => Some(self.loot_subject(lp, target)?),
            None => None,
        };
        let roll = EntityRoll {
            table,
            origin,
            tool: held,
            this: this.as_ref(),
            ..EntityRoll::default()
        };
        match self.roll_entity_loot(lp, &roll) {
            Ok(stacks) => Some(stacks),
            Err(RollFailure::UnknownTable) => None,
            Err(error) => {
                log::error!("loot table {table}: {error}");
                None
            }
        }
    }
}
