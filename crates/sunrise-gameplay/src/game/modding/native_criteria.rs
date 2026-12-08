//! A mod's own advancement criteria triggers (docs/modding/src/how-to/native-mods.md,
//! "Advancement triggers"). An advancement of a content mod or a world's data
//! pack names a trigger of the mod's (`mymod:pipe_connected`); the tree keeps
//! it as it keeps vanilla's, and the mod fires it where its event happens.
use super::advancements::{View, item_view};
use crate::game::loot_facts::{level_id_for_loan, loot_operands_with};
use crate::game::server_side::level_loan::LevelLoanScope;
use mod_api::{
    CriterionContext, CriterionTest, CriterionTestError, Identifier, PlayerRef,
    TriggerCriterionError,
};
use serde_json::Value;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_items::items::Items;
use sunrise_items::random_sequences::RandomSequences;
use sunrise_level::world::loan::RandomLoan;
use sunrise_sim::advancements as adv;
use sunrise_world::loot::access::{LootCx, LootFacts, LootOps, LootParam, ParamSet};

/// One open criterion of a mod's trigger, as the mod's test sees it.
struct NativeCriterion<'a> {
    conditions: &'a Value,
    world: &'a dyn adv::World,
}

impl CriterionContext for NativeCriterion<'_> {
    fn conditions(&self) -> &Value {
        self.conditions
    }

    fn item(&self, key: &str, stack: &mod_api::ItemStack) -> Result<bool, CriterionTestError> {
        let stack = sunrise_gameplay_common::game::api_values::stack_value(stack)
            .map_err(CriterionTestError::Stack)?;
        Ok(adv::item(
            &self.conditions[key],
            &item_view(&stack),
            self.world,
        ))
    }
}

impl crate::game::ServerGame<'_> {
    /// Runs the borrowed matcher for this custom trigger in the target player's level.
    pub(in crate::game) fn player_trigger_criterion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: PlayerRef,
        trigger: &Identifier,
        test: &mut dyn CriterionTest,
    ) -> Result<(), TriggerCriterionError> {
        if trigger.namespace().is_empty() || trigger.path().is_empty() {
            return Err(TriggerCriterionError::InvalidTrigger);
        }
        let trigger = trigger.as_str();
        if adv::is_builtin_trigger(trigger) {
            return Err(TriggerCriterionError::BuiltinTrigger);
        }
        self.with_criterion_player(lp, player, |g, lp| {
            g.trigger_mod_criteria(lp, trigger, test)
        })?
    }

    /// Fire only `default_block_use` for a use a mod handled.
    pub(in crate::game) fn player_trigger_block_use(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: PlayerRef,
        pos: [i32; 3],
    ) -> Result<(), TriggerCriterionError> {
        self.with_criterion_player(lp, player, |g, lp| {
            g.trigger_block_use(lp, "minecraft:default_block_use", pos, None)
        })?
    }

    /// Fire only `item_used_on_block` against the pre-use snapshot.
    pub(in crate::game) fn player_trigger_item_used_on_block(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: PlayerRef,
        pos: [i32; 3],
        original: &sunrise_items::items::ItemStack,
    ) -> Result<(), TriggerCriterionError> {
        self.with_criterion_player(lp, player, |g, lp| {
            g.trigger_block_use(lp, "minecraft:item_used_on_block", pos, Some(original))
        })?
    }

    /// The same consume_item criterion path food and potions use, in the player's level.
    pub(in crate::game) fn player_trigger_consume_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: PlayerRef,
        stack: &sunrise_items::items::ItemStack,
    ) -> Result<(), TriggerCriterionError> {
        self.with_criterion_player(lp, player, |g, lp| {
            g.trigger_item(lp, "minecraft:consume_item", stack)
        })
    }

    /// Fire in the player's own level; each predicate decides which world facts it needs.
    fn with_criterion_player<T>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: PlayerRef,
        fire: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> T,
    ) -> Result<T, TriggerCriterionError> {
        if !self.common.is_logical_server() {
            return Err(TriggerCriterionError::NotServer);
        }
        let target = self
            .player_handle_view(lp, player)
            .and_then(|_| self.server_player_body(lp, player))
            .and_then(|body| self.native_entity_target(lp, body.entity()))
            .ok_or(TriggerCriterionError::PlayerUnavailable)?;
        self.for_player(lp, target, fire)
            .ok_or(TriggerCriterionError::PlayerUnavailable)
    }

    /// `trigger` for a mod's trigger, for the player in place: the tests run on the lent level random, then the hits are awarded with it back.
    fn trigger_mod_criteria(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        trigger: &str,
        test: &mut dyn CriterionTest,
    ) -> Result<(), TriggerCriterionError> {
        self.load_advancements(lp);
        if !self.common.adv.tree.by_trigger.contains_key(trigger) {
            return Ok(());
        }
        if self.server.players.actor_fake() || self.no_player_here(lp) {
            return Ok(());
        }
        let me = self.player_entity_for(lp, trigger);
        let player = adv::Entities {
            this: Some(&me),
            origin: me.position,
            tool: None,
            event_block: None,
            target: None,
            interacting: None,
        };
        let tree = self.common.adv.tree.clone();
        let list = tree.by_trigger.get(trigger).map_or(&[][..], Vec::as_slice);
        let pass = Pass {
            trigger,
            tree: &tree,
            list,
            player: &player,
        };
        let level = level_id_for_loan(self, lp).ok_or(TriggerCriterionError::PlayerUnavailable)?;
        let mut scope = LevelLoanScope::<RandomLoan>::open(&mut *self, lp, level)
            .map_err(|_| TriggerCriterionError::PlayerUnavailable)?;
        let ran = scope.run(|game, lp, loan| match_criteria(&*game, &*lp, loan, &pass, test));
        let settled = scope.finish();
        let matched = match (ran, settled) {
            (Ok(matched), Ok(())) => matched,
            _ => return Err(TriggerCriterionError::PlayerUnavailable),
        };
        self.trigger_criteria_with(lp, &tree, &matched.hits, |_, _| true);
        matched.refused.map_or(Ok(()), Err)
    }
}

/// One trigger's open criteria and the player entity their loot-style conditions read.
struct Pass<'a> {
    trigger: &'a str,
    tree: &'a adv::Tree,
    list: &'a [(usize, usize)],
    player: &'a adv::Entities<'a>,
}

/// The criteria that matched before any refusal, and the refusal that ended the pass.
struct Matched {
    hits: Vec<(usize, usize)>,
    refused: Option<TriggerCriterionError>,
}

impl Matched {
    fn refused(error: TriggerCriterionError) -> Self {
        Self {
            hits: Vec::new(),
            refused: Some(error),
        }
    }
}

/// Tests each open criterion in tree order on the lent level random, as `SimpleInstance.player` draws from the level's.
fn match_criteria(
    game: &crate::game::ServerGame<'_>,
    lp: &crate::game::server_side::ServerTurn,
    loan: &mut RandomLoan,
    pass: &Pass<'_>,
    test: &mut dyn CriterionTest,
) -> Matched {
    let Some(tables) = game.server.world_tables.0.as_ref() else {
        return Matched::refused(TriggerCriterionError::Test(CriterionTestError::Refused(
            "the world's loot tables are not loaded".into(),
        )));
    };
    let items: &Items = match &game.common.server_items {
        Some(items) => items,
        None => &tables.items,
    };
    let mut unreached = RandomSequences::default();
    let mut operands = loot_operands_with(
        &game.common,
        tables.tag_generation(),
        items,
        &mut unreached,
        lp,
    );
    let (tags, scores) = (operands.tags, operands.scores());
    let Some(subject) = game.loot_subject(lp, Target::Player) else {
        return Matched::refused(TriggerCriterionError::PlayerUnavailable);
    };
    let Some(this) = subject.reads(lp, tags, scores) else {
        return Matched::refused(TriggerCriterionError::PlayerUnavailable);
    };
    let [x, y, z] = pass.player.origin;
    let facts = LootFacts {
        set: ParamSet::default()
            .with(LootParam::ThisEntity)
            .with(LootParam::Origin),
        origin: Some(Vec3::new(x, y, z)),
        this: Some(this.facts()),
        interacting: None,
        attacker: None,
        direct_attacker: None,
        last_damage_player: None,
        damage: None,
        tool: None,
        explosion_radius: None,
        block: None,
        enchantment_level: None,
        luck: 0.0,
    };
    let (reads, _pool, mut effects, caps) = operands.split();
    let mut cx = LootCx {
        ops: LootOps {
            facts: &facts,
            reads: &reads,
            items: &caps,
            dynamic: None,
            effects: &mut effects,
        },
        stream: &mut loan.random,
    };
    let view = View(game, lp);
    let mut matched = Matched {
        hits: Vec::new(),
        refused: None,
    };
    for &(ai, ci) in pass.list {
        let advancement = &pass.tree.list[ai];
        let criterion = &advancement.criteria[ci];
        let progress = &lp.common.pl.adv_progress;
        if progress.has(&advancement.id, &criterion.name) || progress.done(advancement) {
            continue;
        }
        let context = NativeCriterion {
            conditions: &criterion.conditions,
            world: &view,
        };
        let hit = match mod_api::__private::game::run_criterion_test(
            pass.trigger,
            &mut *test,
            &context,
        ) {
            Ok(true) => match &criterion.player {
                None => true,
                Some(pred) => match pred.test(pass.player, &view, &mut cx) {
                    Ok(hit) => hit,
                    Err(error) => {
                        matched.refused = Some(TriggerCriterionError::Test(
                            CriterionTestError::Refused(error.to_string()),
                        ));
                        break;
                    }
                },
            },
            Ok(false) => false,
            Err(error) => {
                matched.refused = Some(error);
                break;
            }
        };
        if hit {
            matched.hits.push((ai, ci));
        }
    }
    matched
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;
