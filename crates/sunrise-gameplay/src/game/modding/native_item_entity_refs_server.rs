//! Server-side dropped-item handle reads and writes for native mods.
use super::commands::Target;
use mod_api::{EntityRef, ItemEntityRef, ItemStackView};
use sunrise_gameplay_common::game::api_values::{project_stack, stack_read_metadata};
use sunrise_items::items::ItemStack;
use sunrise_sim::lan::playerdata::{ints_uuid, uuid_ints};

impl crate::game::ServerGame<'_> {
    /// `ItemEntity.playerTouch(player)` now: see `ItemEntitiesBackendMut::player_touch_item`.
    pub(in crate::game) fn player_touch_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: mod_api::PlayerRef,
        item: ItemEntityRef,
    ) -> Result<u32, mod_api::PickupError> {
        use mod_api::PickupError;
        let turn = self.native_touch_turn(lp, player)?;
        self.native_item_entity_index(lp, item, None)
            .ok_or(PickupError::Stale)?;
        let id = item.entity().id();
        let mut taken = 0;
        turn.run(lp, self, |game, lp| {
            taken = game.native_touch_item_now(lp, id)
        })
        .ok_or(PickupError::Stale)?;
        Ok(taken)
    }

    /// `ExperienceOrb.playerTouch(player)` now: see `ItemEntitiesBackendMut::player_touch_orb`.
    pub(in crate::game) fn player_touch_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: mod_api::PlayerRef,
        orb: mod_api::ExperienceOrbRef,
    ) -> Result<bool, mod_api::PickupError> {
        use mod_api::PickupError;
        let turn = self.native_touch_turn(lp, player)?;
        self.native_orb_mut(lp, orb.entity())
            .map_err(|_| PickupError::Stale)?;
        let id = orb.entity().id();
        let mut taken = false;
        turn.run(lp, self, |game, lp| {
            taken = game.native_touch_orb_now(lp, id)
        })
        .ok_or(PickupError::Stale)?;
        Ok(taken)
    }

    /// The receiver of `touch_item` or `touch_orb`: a living player, as the game's own pickup
    /// pass skips the dead (`Player.aiStep` touches only while `getHealth() > 0`). Refused
    /// inside a transaction: the pickup writes the inventory, the statistic, the ground entity
    /// and the experience outside the journal and sends its take packets and sounds at once,
    /// so an abort could not undo it, and restoring a journaled inventory would lose what it
    /// took.
    fn native_touch_turn(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: mod_api::PlayerRef,
    ) -> Result<super::native_server_server::PlayerTurn, mod_api::PickupError> {
        use mod_api::PickupError;
        let turn = self
            .native_living_player_turn(lp, player)
            .map_err(|refusal| {
                if matches!(refusal, mod_api::PlayerDataRefusal::Client) {
                    PickupError::Unavailable
                } else {
                    PickupError::Stale
                }
            })?;
        if self.has_open_transaction() {
            return Err(PickupError::InTransaction);
        }
        Ok(turn)
    }

    /// Resolve the stable item identity, reusing the caller's known slot while it still matches.
    pub(in crate::game) fn native_item_entity_index(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
        hint: Option<usize>,
    ) -> Option<usize> {
        let (Target::Item(_), Some(location)) =
            self.native_entity_target_with_location(lp, item.entity())?
        else {
            return None;
        };
        hint.filter(|&i| {
            lp.common
                .lv
                .entities
                .dropped
                .get(i)
                .is_some_and(|row| row.core.join == location.join)
        })
        .or_else(|| lp.common.lv.entities.dropped.locate(location.join))
    }

    pub(in crate::game) fn server_item_entity(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<ItemEntityRef> {
        let item = ItemEntityRef::new(entity);
        self.native_item_entity_index(lp, item, None).map(|_| item)
    }

    /// Lend `ItemEntity.getItem`. Encode components only when the reader projects the view.
    pub(in crate::game) fn item_entity_stack(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
        read: &mut dyn for<'a> FnMut(ItemStackView<'a>),
    ) -> Option<()> {
        let stack = &lp
            .common
            .lv
            .entities
            .dropped
            .get(self.native_item_entity_index(lp, item, None)?)?
            .stack;
        let metadata = stack_read_metadata(stack).ok()?;
        let project = |metadata| project_stack(stack, metadata).ok();
        read(ItemStackView::resident(metadata, &project));
        Some(())
    }

    /// Writes a stack using `ItemEntity.setItem`; None clears it.
    pub(in crate::game) fn item_entity_set_stack(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
        stack: Option<ItemStack>,
    ) -> bool {
        let Some(index) = self.native_item_entity_index(lp, item, None) else {
            return false;
        };
        self.journal_set_item_entity_at(lp, index, stack);
        true
    }

    /// The signed pickup delay; the infinite sentinel reads as vanilla's 32767.
    pub(in crate::game) fn item_entity_pickup_delay(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> Option<i32> {
        Some(
            lp.common.lv.entities.dropped[self.native_item_entity_index(lp, item, None)?]
                .pickup_delay,
        )
    }

    /// `ItemEntity.setPickUpDelay`.
    pub(in crate::game) fn item_entity_set_pickup_delay(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
        ticks: i32,
    ) -> bool {
        let Some(index) = self.native_item_entity_index(lp, item, None) else {
            return false;
        };
        self.journal_set_item_pickup_delay(lp, index, ticks);
        true
    }

    /// `ItemEntity.setDefaultPickUpDelay`: ten ticks.
    pub(in crate::game) fn item_entity_set_default_pickup_delay(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> bool {
        self.item_entity_set_pickup_delay(lp, item, 10)
    }

    /// `ItemEntity.setNoPickUpDelay`.
    pub(in crate::game) fn item_entity_set_no_pickup_delay(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> bool {
        self.item_entity_set_pickup_delay(lp, item, 0)
    }

    /// `ItemEntity.setNeverPickUp`: the infinite-delay sentinel 32767.
    pub(in crate::game) fn item_entity_set_never_pickup(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> bool {
        self.item_entity_set_pickup_delay(
            lp,
            item,
            sunrise_sim::entities::ItemEntity::INFINITE_PICKUP_DELAY,
        )
    }

    /// `ItemEntity.getAge`, including negative lifetime sentinels.
    pub(in crate::game) fn item_entity_age(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> Option<i32> {
        Some(
            lp.common
                .lv
                .entities
                .dropped
                .get(self.native_item_entity_index(lp, item, None)?)?
                .age,
        )
    }

    /// The UUID set by `ItemEntity.setTarget`, limiting pickup to that player.
    pub(in crate::game) fn item_entity_target(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> Option<u128> {
        lp.common
            .lv
            .entities
            .dropped
            .get(self.native_item_entity_index(lp, item, None)?)?
            .target
            .map(ints_uuid)
    }

    /// `ItemEntity.setTarget`; None allows any player to pick it up.
    pub(in crate::game) fn item_entity_set_target(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
        target: Option<u128>,
    ) -> bool {
        let Some(index) = self.native_item_entity_index(lp, item, None) else {
            return false;
        };
        self.journal_set_item_target(lp, index, target.map(uuid_ints));
        true
    }

    /// `ItemEntity.getOwner`: the thrower as a resolved entity, not the pickup target.
    pub(in crate::game) fn item_entity_owner(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        item: ItemEntityRef,
    ) -> Option<EntityRef> {
        let uuid = lp
            .common
            .lv
            .entities
            .dropped
            .get(self.native_item_entity_index(lp, item, None)?)?
            .thrower?;
        let target = self.target_by_uuid(lp, ints_uuid(uuid))?;
        if self.target_level(lp, target) != lp.common.lv.dim() {
            return None;
        }
        let id = sunrise_gameplay_common::game::entity_ids::entity_id_bits(
            self.network_entity_id(lp, target)?,
        );
        self.entity(lp, id)
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;
use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::native_entity_refs::tests::with_game;
    use sunrise_core::geometry::Vec3;
    use sunrise_gameplay_common::game::SideGame as _;
    use sunrise_gameplay_common::game::native_item_entity_refs::NativeItemEntityRefsGameExt1 as _;
    use sunrise_gameplay_common::game::native_server::NativeServerGameExt1 as _;
    use sunrise_gameplay_common::game::test_fixtures::fixture_resident_column;

    /// `PlayerRef::touch_item` and `touch_orb` (#6126): a guest takes a dropped stack and an
    /// orb through the game's own pickup, honouring the pickup delay and `takeXpDelay`.
    #[test]
    #[ignore = "daily"]
    fn a_guest_touches_an_item_and_an_orb_through_the_game_pickup() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let guest = game.player(lp, 12).unwrap();
                let held =
                    |game: &mut crate::game::ServerGame<'_>,
                     lp: &mut crate::game::server_side::ServerTurn| {
                        game.as_player(lp, 12, |_, lp| {
                            lp.common
                                .pl
                                .inventory
                                .iter()
                                .flatten()
                                .map(|s| s.count)
                                .sum::<u32>()
                        })
                        .unwrap()
                    };
                let before = held(game, lp);

                // The pickup delay refuses it, as `ItemEntity.playerTouch` does.
                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:stone", 5),
                    [3.0, 64.0, 5.0],
                    [0.0; 3],
                    10,
                );
                let item = game
                    .item_entity(
                        lp,
                        game.entity(lp, lp.common.lv.entities.dropped[0].core.id)
                            .unwrap(),
                    )
                    .unwrap();
                assert_eq!(guest.touch_item(&mut game.at(lp), item), Ok(0));
                assert_eq!(lp.common.lv.entities.dropped.len(), 1);
                assert!(item.set_no_pickup_delay(&mut game.at(lp)));
                assert_eq!(guest.touch_item(&mut game.at(lp), item), Ok(5));
                assert!(
                    lp.common.lv.entities.dropped.is_empty(),
                    "the whole stack went in"
                );
                assert_eq!(held(game, lp), before + 5);
                assert_eq!(
                    guest.touch_item(&mut game.at(lp), item),
                    Err(mod_api::PickupError::Stale),
                    "the item is gone"
                );

                // An orb: taken once, then `takeXpDelay` refuses the next.
                game.add_orb(lp, [3.0, 64.0, 5.0], 7);
                game.add_orb(lp, [3.0, 64.0, 5.0], 3);
                let orb = |game: &mut crate::game::ServerGame<'_>,
                           lp: &mut crate::game::server_side::ServerTurn,
                           i: usize| {
                    let entity = game
                        .entity(lp, lp.common.lv.entities.orbs[i].core.id)
                        .unwrap();
                    mod_api::prelude::EntitiesServerHost::experience_orb(&game.at(lp), entity)
                        .unwrap()
                        .unwrap()
                };
                let (first, second) = (orb(game, lp, 0), orb(game, lp, 1));
                assert_eq!(guest.touch_orb(&mut game.at(lp), first), Ok(true));
                assert_eq!(lp.common.lv.entities.orbs.len(), 1);
                assert_eq!(guest.exp_cooldown(&game.at_ref(lp)), Some(2));
                assert_eq!(guest.touch_orb(&mut game.at(lp), second), Ok(false));
                assert_eq!(
                    lp.common.lv.entities.orbs.len(),
                    1,
                    "the delay left it on the ground"
                );
                assert_eq!(
                    guest.touch_orb(&mut game.at(lp), first),
                    Err(mod_api::PickupError::Stale)
                );
            });
        });
    }

    /// `PlayerRef::touch_item` and `touch_orb` (#6126) for the host's own player: the same
    /// pickup delay, stack, `takeXpDelay` and experience as the pass gives it.
    #[test]
    #[ignore = "daily"]
    fn the_host_player_touches_an_item_and_an_orb_through_the_game_pickup() {
        with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let console_body = Box::new(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                game.with_console_body(lp, console_body, |game, lp| {
                    crate::game::native_entity_refs::tests::bind_local_player(game, lp, 20, 123);
                    let player = game.player(lp, 123).unwrap();
                    let held = |lp: &crate::game::server_side::ServerTurn| {
                        lp.common
                            .pl
                            .inventory
                            .iter()
                            .flatten()
                            .map(|s| s.count)
                            .sum::<u32>()
                    };
                    let before = held(lp);

                    // The pickup delay refuses it, as `ItemEntity.playerTouch` does.
                    game.spawn_item(
                        lp,
                        ItemStack::new("minecraft:stone", 5),
                        [8.0, 64.0, 8.0],
                        [0.0; 3],
                        10,
                    );
                    let item = game
                        .item_entity(
                            lp,
                            game.entity(lp, lp.common.lv.entities.dropped[0].core.id)
                                .unwrap(),
                        )
                        .unwrap();
                    assert_eq!(player.touch_item(&mut game.at(lp), item), Ok(0));
                    assert_eq!(lp.common.lv.entities.dropped.len(), 1);
                    assert!(item.set_no_pickup_delay(&mut game.at(lp)));
                    assert_eq!(player.touch_item(&mut game.at(lp), item), Ok(5));
                    assert!(
                        lp.common.lv.entities.dropped.is_empty(),
                        "the whole stack went in"
                    );
                    assert_eq!(held(lp), before + 5);
                    assert_eq!(
                        player.touch_item(&mut game.at(lp), item),
                        Err(mod_api::PickupError::Stale),
                        "the item is gone"
                    );

                    // An orb out of reach: taken once, then `takeXpDelay` refuses the next.
                    lp.pl.xp_delay = 0;
                    lp.common.pl.experience = Default::default();
                    game.add_orb(lp, [8.0, 64.0, 8.0], 7);
                    game.add_orb(lp, [8.0, 64.0, 8.0], 3);
                    let orb = |game: &mut crate::game::ServerGame<'_>,
                               lp: &mut crate::game::server_side::ServerTurn,
                               i: usize| {
                        let entity = game
                            .entity(lp, lp.common.lv.entities.orbs[i].core.id)
                            .unwrap();
                        mod_api::prelude::EntitiesServerHost::experience_orb(&game.at(lp), entity)
                            .unwrap()
                            .unwrap()
                    };
                    let (first, second) = (orb(game, lp, 0), orb(game, lp, 1));
                    assert_eq!(player.touch_orb(&mut game.at(lp), first), Ok(true));
                    assert_eq!(lp.common.lv.entities.orbs.len(), 1);
                    assert_eq!(lp.common.pl.experience.total, 7);
                    assert_eq!(player.exp_cooldown(&game.at_ref(lp)), Some(2));
                    assert_eq!(player.touch_orb(&mut game.at(lp), second), Ok(false));
                    assert_eq!(
                        lp.common.lv.entities.orbs.len(),
                        1,
                        "the delay left it on the ground"
                    );
                    assert_eq!(lp.common.pl.experience.total, 7);
                    assert_eq!(
                        player.touch_orb(&mut game.at(lp), first),
                        Err(mod_api::PickupError::Stale)
                    );
                })
            });
        });
    }

    /// Vetoes every `pickup_xp`, counting the calls.
    struct VetoOrbs(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for VetoOrbs {
        fn pickup_xp(
            &self,
            _: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PickupXpEvent<'_>,
        ) -> mod_api::Flow {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            mod_api::Flow::Cancel
        }
    }

    /// `PlayerRef::touch_orb` fires `pickup_xp` first, for the host's own player and for a
    /// guest: a veto leaves the orb whole and `takeXpDelay` at 0, as in
    /// `ExperienceOrb.playerTouch` (NeoForge's `PlayerXpEvent.PickupXp`).
    #[test]
    #[ignore = "daily"]
    fn a_pickup_xp_veto_refuses_a_touched_orb_for_the_host_and_for_a_guest() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let mods = vec![mod_api::ModEntry::new(
            "veto-orbs",
            Box::new(VetoOrbs(Arc::clone(&calls))),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_game(|game| {
                game.with_turn(|game, lp| {
                    fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                    let console_body = Box::new(sunrise_sim::motion::PlayerMotion::new(
                        game.motion,
                        Vec3::new(3.0, 64.0, 5.0),
                    ));
                    game.with_console_body(lp, console_body, |game, lp| {
                        crate::game::native_entity_refs::tests::bind_local_player(
                            game, lp, 20, 123,
                        );
                        let player = game.player(lp, 123).unwrap();
                        lp.pl.xp_delay = 0;
                        lp.common.pl.experience = Default::default();
                        game.add_orb(lp, [8.0, 64.0, 8.0], 7);
                        let orb_entity = game
                            .entity(lp, lp.common.lv.entities.orbs[0].core.id)
                            .unwrap();
                        let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                            &game.at(lp),
                            orb_entity,
                        )
                        .unwrap()
                        .unwrap();
                        assert_eq!(player.touch_orb(&mut game.at(lp), orb), Ok(false));
                        assert_eq!(calls.load(Ordering::Relaxed), 1);
                        assert_eq!(
                            (
                                lp.common.lv.entities.orbs.len(),
                                lp.common.lv.entities.orbs[0].count
                            ),
                            (1, 1)
                        );
                        assert_eq!(lp.common.pl.experience.total, 0);
                        assert_eq!(player.exp_cooldown(&game.at_ref(lp)), Some(0));
                    })
                });
            });
            crate::game::native_guest_turn_tests::with_guests(|game| {
                game.with_turn(|game, lp| {
                    // A guest's pickup asks the mods on a server.
                    game.options.dedicated = Some(Vec::new());
                    fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                    let guest = game.player(lp, 12).unwrap();
                    game.add_orb(lp, [3.0, 64.0, 5.0], 7);
                    let orb_entity = game
                        .entity(lp, lp.common.lv.entities.orbs[0].core.id)
                        .unwrap();
                    let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                        &game.at(lp),
                        orb_entity,
                    )
                    .unwrap()
                    .unwrap();
                    assert_eq!(guest.touch_orb(&mut game.at(lp), orb), Ok(false));
                    assert_eq!(calls.load(Ordering::Relaxed), 2);
                    assert_eq!(
                        (
                            lp.common.lv.entities.orbs.len(),
                            lp.common.lv.entities.orbs[0].count
                        ),
                        (1, 1)
                    );
                    assert_eq!(guest.exp_cooldown(&game.at_ref(lp)), Some(0));
                });
            });
        });
    }

    /// Answers `item_picked_up` with `answer` and records each `item_picked_up_post` as
    /// (player, original count, remainder count).
    #[derive(Clone, Default)]
    struct TouchProbe {
        answer: std::sync::Arc<std::sync::Mutex<mod_api::TriState>>,
        notices: std::sync::Arc<std::sync::Mutex<Vec<(u128, u32, Option<u32>)>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for TouchProbe {
        fn item_picked_up(
            &self,
            _: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::ItemPickedUpEvent<'_>,
        ) {
            *event.can_pickup = *self.answer.lock().unwrap();
        }
        fn item_picked_up_post(
            &self,
            _: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::ItemPickedUpPostEvent<'_>,
        ) {
            self.notices.lock().unwrap().push((
                event.player,
                event.original.count(),
                event.remaining.as_ref().map(|rest| rest.count()),
            ));
        }
    }

    impl TouchProbe {
        fn answer(&self, answer: mod_api::TriState) {
            *self.answer.lock().unwrap() = answer;
        }
        fn take(&self) -> Vec<(u128, u32, Option<u32>)> {
            std::mem::take(&mut *self.notices.lock().unwrap())
        }
    }

    /// `PlayerRef::touch_item` (#6126) with an `item_picked_up_post` listener: 8 apples offered
    /// and 5 fit, so the inventory takes 5, the listener hears the remainder 3 and the 3 stay on
    /// the ground (`ItemEntity.playerTouch`), for the host's own player and for a guest in
    /// its own turn. Then a target set to another player and an `item_picked_up` veto refuse
    /// it, and a creative player takes the whole rest.
    #[test]
    #[ignore = "daily"]
    fn a_post_listener_hears_a_partial_touch_and_the_rest_stays_on_the_ground() {
        let probe = TouchProbe::default();
        let mods = vec![mod_api::ModEntry::new(
            "touch-probe",
            Box::new(probe.clone()),
        )]
        .into();
        let stone = || Some(ItemStack::new("minecraft:stone", 64));
        mod_platform::testing::with_mods(mods, || {
            with_game(|game| {
                game.with_turn(|game, lp| {
                    fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                    let console_body = Box::new(sunrise_sim::motion::PlayerMotion::new(
                        game.motion,
                        Vec3::new(3.0, 64.0, 5.0),
                    ));
                    game.with_console_body(lp, console_body, |game, lp| {
                        crate::game::native_entity_refs::tests::bind_local_player(
                            game, lp, 20, 123,
                        );
                        let player = game.player(lp, 123).unwrap();
                        lp.common.pl.inventory.fill(stone());
                        lp.common.pl.offhand = stone();
                        lp.common.pl.inventory[0] = Some(ItemStack::new("minecraft:apple", 59));
                        game.spawn_item(
                            lp,
                            ItemStack::new("minecraft:apple", 8),
                            [8.0, 64.0, 8.0],
                            [0.0; 3],
                            0,
                        );
                        let item = game
                            .item_entity(
                                lp,
                                game.entity(lp, lp.common.lv.entities.dropped[0].core.id)
                                    .unwrap(),
                            )
                            .unwrap();
                        assert_eq!(player.touch_item(&mut game.at(lp), item), Ok(5));
                        assert_eq!(
                            lp.common
                                .lv
                                .entities
                                .dropped
                                .iter()
                                .map(|d| d.stack.count)
                                .collect::<Vec<_>>(),
                            vec![3],
                            "what did not fit stays on the ground"
                        );
                        assert_eq!(
                            lp.common.pl.inventory[0].as_ref().map(|s| s.count),
                            Some(64)
                        );
                        assert_eq!(probe.take(), vec![(123, 8, Some(3))]);

                        // Room again, but the item is another player's.
                        lp.common.pl.inventory[0] = None;
                        assert!(item.set_target(&mut game.at(lp), Some(999)));
                        assert_eq!(player.touch_item(&mut game.at(lp), item), Ok(0));
                        assert_eq!(lp.common.lv.entities.dropped[0].stack.count, 3);
                        assert!(probe.take().is_empty());

                        // Anyone's again, but `item_picked_up` refuses it.
                        assert!(item.set_target(&mut game.at(lp), None));
                        probe.answer(mod_api::TriState::False);
                        assert_eq!(player.touch_item(&mut game.at(lp), item), Ok(0));
                        assert_eq!(lp.common.lv.entities.dropped[0].stack.count, 3);
                        assert!(probe.take().is_empty());

                        // A creative player with a full inventory takes the whole rest.
                        probe.answer(mod_api::TriState::Default);
                        lp.common.pl.inventory[0] = stone();
                        lp.common.pl.creative = true;
                        assert_eq!(player.touch_item(&mut game.at(lp), item), Ok(3));
                        assert!(lp.common.lv.entities.dropped.is_empty());
                        assert_eq!(probe.take(), vec![(123, 3, None)]);
                    })
                });
            });
            crate::game::native_guest_turn_tests::with_guests(|game| {
                game.with_turn(|game, lp| {
                    fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                    let guest = game.player(lp, 12).unwrap();
                    let set_first = |game: &mut crate::game::ServerGame<'_>,
                                     first: Option<ItemStack>| {
                        let host = game.server.lan.as_ref().unwrap();
                        let common = &mut game.server.players.by_conn_mut(host, 12).unwrap().common;
                        common.inventory.fill(stone());
                        common.offhand = stone();
                        common.inventory[0] = first;
                    };
                    let first = |game: &crate::game::ServerGame<'_>| {
                        let host = game.server.lan.as_ref().unwrap();
                        let record = game.server.players.by_conn(host, 12).unwrap();
                        record.common.inventory[0]
                            .as_ref()
                            .map(|s| (String::from(&*s.item), s.count))
                    };
                    set_first(game, Some(ItemStack::new("minecraft:apple", 59)));
                    game.spawn_item(
                        lp,
                        ItemStack::new("minecraft:apple", 8),
                        [3.0, 64.0, 5.0],
                        [0.0; 3],
                        0,
                    );
                    let item = game
                        .item_entity(
                            lp,
                            game.entity(lp, lp.common.lv.entities.dropped[0].core.id)
                                .unwrap(),
                        )
                        .unwrap();
                    assert_eq!(guest.touch_item(&mut game.at(lp), item), Ok(5));
                    assert_eq!(
                        lp.common
                            .lv
                            .entities
                            .dropped
                            .iter()
                            .map(|d| d.stack.count)
                            .collect::<Vec<_>>(),
                        vec![3],
                        "what did not fit stays on the ground"
                    );
                    assert_eq!(first(game), Some(("minecraft:apple".to_owned(), 64)));
                    assert_eq!(probe.take(), vec![(12, 8, Some(3))]);

                    // Room again, but the item is another player's.
                    set_first(game, None);
                    assert!(item.set_target(&mut game.at(lp), Some(999)));
                    assert_eq!(guest.touch_item(&mut game.at(lp), item), Ok(0));
                    assert_eq!(lp.common.lv.entities.dropped[0].stack.count, 3);
                    assert_eq!(first(game), None);
                    assert!(probe.take().is_empty());

                    // Anyone's again, but `item_picked_up` refuses it.
                    assert!(item.set_target(&mut game.at(lp), None));
                    probe.answer(mod_api::TriState::False);
                    assert_eq!(guest.touch_item(&mut game.at(lp), item), Ok(0));
                    assert_eq!(lp.common.lv.entities.dropped[0].stack.count, 3);
                    assert_eq!(first(game), None);
                    assert!(probe.take().is_empty());

                    // A creative guest with a full inventory takes the whole rest.
                    probe.answer(mod_api::TriState::Default);
                    set_first(game, stone());
                    game.server
                        .lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(12, |g| g.game_mode = 1)
                        .unwrap();
                    assert_eq!(guest.touch_item(&mut game.at(lp), item), Ok(3));
                    assert!(lp.common.lv.entities.dropped.is_empty());
                    assert_eq!(probe.take(), vec![(12, 3, None)]);
                });
            });
        });
    }

    /// `PlayerRef::touch_item` and `touch_orb` (#6126) refuse a dead guest (`Err(Stale)`), as
    /// the game's pickup skips the dead, and any player inside an open transaction
    /// (`Err(InTransaction)`), which could not undo a pickup. Nothing is taken either way.
    #[test]
    #[ignore = "daily"]
    fn a_dead_player_or_an_open_transaction_refuses_a_touch() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let (dead, living) = (game.player(lp, 12).unwrap(), game.player(lp, 13).unwrap());
                let held = |game: &crate::game::ServerGame<'_>, conn: u32| {
                    let host = game.server.lan.as_ref().unwrap();
                    let guest = host.hub.guest(conn).unwrap();
                    let record = game.server.players.by_conn(host, conn).unwrap();
                    (
                        record
                            .common
                            .inventory
                            .iter()
                            .flatten()
                            .map(|s| s.count)
                            .sum::<u32>(),
                        guest.xp_total,
                    )
                };
                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:stone", 5),
                    [3.0, 64.0, 5.0],
                    [0.0; 3],
                    0,
                );
                game.add_orb(lp, [3.0, 64.0, 5.0], 7);
                let item = game
                    .item_entity(
                        lp,
                        game.entity(lp, lp.common.lv.entities.dropped[0].core.id)
                            .unwrap(),
                    )
                    .unwrap();
                let orb_entity = game
                    .entity(lp, lp.common.lv.entities.orbs[0].core.id)
                    .unwrap();
                let orb =
                    mod_api::prelude::EntitiesServerHost::experience_orb(&game.at(lp), orb_entity)
                        .unwrap()
                        .unwrap();
                let (dead_before, living_before) = (held(game, 12), held(game, 13));

                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(12, |g| {
                        g.health = 0.0;
                        g.dead = true;
                    })
                    .unwrap();
                assert_eq!(
                    dead.touch_item(&mut game.at(lp), item),
                    Err(mod_api::PickupError::Stale)
                );
                assert_eq!(
                    dead.touch_orb(&mut game.at(lp), orb),
                    Err(mod_api::PickupError::Stale)
                );
                assert_eq!(held(game, 12), dead_before);

                let inside: Result<_, ()> = game.storage_transaction(lp, |game, lp, _| {
                    Ok((
                        living.touch_item(&mut game.at(lp), item),
                        living.touch_orb(&mut game.at(lp), orb),
                    ))
                });
                assert_eq!(
                    inside,
                    Ok((
                        Err(mod_api::PickupError::InTransaction),
                        Err(mod_api::PickupError::InTransaction)
                    ))
                );
                assert_eq!(held(game, 13), living_before);
                assert_eq!(lp.common.lv.entities.dropped.len(), 1);
                assert_eq!(
                    (
                        lp.common.lv.entities.orbs.len(),
                        lp.common.lv.entities.orbs[0].count
                    ),
                    (1, 1)
                );
            });
        });
    }
}
