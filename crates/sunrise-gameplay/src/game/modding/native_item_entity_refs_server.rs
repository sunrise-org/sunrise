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
        player: mod_api::PlayerRef,
        item: ItemEntityRef,
    ) -> Result<u32, mod_api::PickupError> {
        use mod_api::PickupError;
        let turn = self.native_touch_turn(player)?;
        // The handle resolves in the level in place only, so an item of another level is stale.
        self.native_item_entity_index(item, None)
            .ok_or(PickupError::Stale)?;
        let id = item.entity().id();
        // A listener of this item's own pickup: the outer pickup decides it, so this takes none.
        if self.server.touching_items.contains(&id) {
            return Ok(0);
        }
        let mut taken = 0;
        turn.run(self, |game| taken = game.native_touch_item_now(id).accepted)
            .ok_or(PickupError::Stale)?;
        Ok(taken)
    }

    /// `ExperienceOrb.playerTouch(player)` now: see `ItemEntitiesBackendMut::player_touch_orb`.
    pub(in crate::game) fn player_touch_orb(
        &mut self,
        player: mod_api::PlayerRef,
        orb: mod_api::ExperienceOrbRef,
    ) -> Result<bool, mod_api::PickupError> {
        use mod_api::PickupError;
        let turn = self.native_touch_turn(player)?;
        self.native_orb_mut(orb.entity())
            .map_err(|_| PickupError::Stale)?;
        let id = orb.entity().id();
        // `native_orb_mut` also finds an orb of a parked level: as for an item, only an orb of
        // the level in place is touched, and another level's is stale.
        if !self.common.entities.orbs.iter().any(|o| o.core.id == id) {
            return Err(PickupError::Stale);
        }
        // A callback of this orb's own pickup (`pickup_xp`, the cooldown notice, Mending's, the
        // experience change), for any player: the outer pickup decides it, so this takes none
        // and fires nothing, and one count gives its value once.
        if self.server.touching_orbs.contains(&id) {
            return Ok(false);
        }
        let mut taken = false;
        turn.run(self, |game| taken = game.native_touch_orb_now(id))
            .ok_or(PickupError::Stale)?;
        Ok(taken)
    }

    /// The receiver of `touch_item` or `touch_orb`: a living player, as the game's own pickup
    /// pass skips the dead (`Player.aiStep` touches only while `getHealth() > 0`), standing in
    /// the level in place: a pickup takes an entity of the player's own level only
    /// (`Player.aiStep` touches `level().getEntities`), so a player of another level is
    /// `OtherLevel`. Refused inside a transaction: the pickup writes the inventory, the
    /// statistic, the ground entity and the experience outside the journal and sends its take
    /// packets and sounds at once, so an abort could not undo it, and restoring a journaled
    /// inventory would lose what it took.
    fn native_touch_turn(
        &self,
        player: mod_api::PlayerRef,
    ) -> Result<super::native_server_server::PlayerTurn, mod_api::PickupError> {
        use super::native_server_server::PlayerTurn;
        use mod_api::PickupError;
        let turn = self.native_living_player_turn(player).map_err(|refusal| {
            if matches!(refusal, mod_api::PlayerDataRefusal::Client) {
                PickupError::Unavailable
            } else {
                PickupError::Stale
            }
        })?;
        let here = match &turn {
            PlayerTurn::Acting => self.acting_in_level_in_place(),
            PlayerTurn::Parked(conn) => self
                .server
                .lan
                .as_ref()
                .and_then(|host| host.hub.guest(*conn))
                .is_some_and(|guest| guest.dimension == self.common.dim.id()),
        };
        if !here {
            return Err(PickupError::OtherLevel);
        }
        if self.has_open_transaction() {
            return Err(PickupError::InTransaction);
        }
        Ok(turn)
    }

    /// Resolve the stable item identity, reusing the caller's known slot while it still matches.
    pub(in crate::game) fn native_item_entity_index(
        &self,
        item: ItemEntityRef,
        hint: Option<usize>,
    ) -> Option<usize> {
        let (Target::Item(_), Some(location)) =
            self.native_entity_target_with_location(item.entity())?
        else {
            return None;
        };
        hint.filter(|&i| {
            self.common
                .entities
                .dropped
                .get(i)
                .is_some_and(|row| row.core.join == location.join)
        })
        .or_else(|| self.common.entities.dropped.locate(location.join))
    }

    pub(in crate::game) fn server_item_entity(&self, entity: EntityRef) -> Option<ItemEntityRef> {
        let item = ItemEntityRef::new(entity);
        self.native_item_entity_index(item, None).map(|_| item)
    }

    /// Lend `ItemEntity.getItem`. Encode components only when the reader projects the view.
    pub(in crate::game) fn item_entity_stack(
        &self,
        item: ItemEntityRef,
        read: &mut dyn for<'a> FnMut(ItemStackView<'a>),
    ) -> Option<()> {
        let stack = &self
            .common
            .entities
            .dropped
            .get(self.native_item_entity_index(item, None)?)?
            .stack;
        let metadata = stack_read_metadata(stack).ok()?;
        let project = |metadata| project_stack(stack, metadata).ok();
        read(ItemStackView::resident(metadata, &project));
        Some(())
    }

    /// Writes a stack using `ItemEntity.setItem`; None clears it.
    pub(in crate::game) fn item_entity_set_stack(
        &mut self,
        item: ItemEntityRef,
        stack: Option<ItemStack>,
    ) -> bool {
        let Some(index) = self.native_item_entity_index(item, None) else {
            return false;
        };
        self.journal_set_item_entity_at(index, stack);
        true
    }

    /// The signed pickup delay; the infinite sentinel reads as vanilla's 32767.
    pub(in crate::game) fn item_entity_pickup_delay(&self, item: ItemEntityRef) -> Option<i32> {
        Some(self.common.entities.dropped[self.native_item_entity_index(item, None)?].pickup_delay)
    }

    /// `ItemEntity.setPickUpDelay`.
    pub(in crate::game) fn item_entity_set_pickup_delay(
        &mut self,
        item: ItemEntityRef,
        ticks: i32,
    ) -> bool {
        let Some(index) = self.native_item_entity_index(item, None) else {
            return false;
        };
        self.journal_set_item_pickup_delay(index, ticks);
        true
    }

    /// `ItemEntity.setDefaultPickUpDelay`: ten ticks.
    pub(in crate::game) fn item_entity_set_default_pickup_delay(
        &mut self,
        item: ItemEntityRef,
    ) -> bool {
        self.item_entity_set_pickup_delay(item, 10)
    }

    /// `ItemEntity.setNoPickUpDelay`.
    pub(in crate::game) fn item_entity_set_no_pickup_delay(&mut self, item: ItemEntityRef) -> bool {
        self.item_entity_set_pickup_delay(item, 0)
    }

    /// `ItemEntity.setNeverPickUp`: the infinite-delay sentinel 32767.
    pub(in crate::game) fn item_entity_set_never_pickup(&mut self, item: ItemEntityRef) -> bool {
        self.item_entity_set_pickup_delay(
            item,
            sunrise_sim::entities::ItemEntity::INFINITE_PICKUP_DELAY,
        )
    }

    /// `ItemEntity.getAge`, including negative lifetime sentinels.
    pub(in crate::game) fn item_entity_age(&self, item: ItemEntityRef) -> Option<i32> {
        Some(
            self.common
                .entities
                .dropped
                .get(self.native_item_entity_index(item, None)?)?
                .age,
        )
    }

    /// The UUID set by `ItemEntity.setTarget`, limiting pickup to that player.
    pub(in crate::game) fn item_entity_target(&self, item: ItemEntityRef) -> Option<u128> {
        self.common
            .entities
            .dropped
            .get(self.native_item_entity_index(item, None)?)?
            .target
            .map(ints_uuid)
    }

    /// `ItemEntity.setTarget`; None allows any player to pick it up.
    pub(in crate::game) fn item_entity_set_target(
        &mut self,
        item: ItemEntityRef,
        target: Option<u128>,
    ) -> bool {
        let Some(index) = self.native_item_entity_index(item, None) else {
            return false;
        };
        self.journal_set_item_target(index, target.map(uuid_ints));
        true
    }

    /// `ItemEntity.getOwner`: the thrower as a resolved entity, not the pickup target.
    pub(in crate::game) fn item_entity_owner(&self, item: ItemEntityRef) -> Option<EntityRef> {
        let uuid = self
            .common
            .entities
            .dropped
            .get(self.native_item_entity_index(item, None)?)?
            .thrower?;
        let target = self.target_by_uuid(ints_uuid(uuid))?;
        if self.target_level(target) != self.common.dim {
            return None;
        }
        let id = sunrise_gameplay_common::game::entity_ids::entity_id_bits(
            self.network_entity_id(target)?,
        );
        self.entity(id)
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
    use sunrise_gameplay_common::game::native_item_entity_refs::NativeItemEntityRefsGameExt1 as _;
    use sunrise_gameplay_common::game::native_server::NativeServerGameExt1 as _;
    use sunrise_gameplay_common::game::test_fixtures::fixture_resident_column;

    /// `PlayerRef::touch_item` and `touch_orb` (#6126): a guest takes a dropped stack and an
    /// orb through the game's own pickup, honouring the pickup delay and `takeXpDelay`.
    #[test]
    #[ignore = "daily"]
    fn a_guest_touches_an_item_and_an_orb_through_the_game_pickup() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            let guest = game.player(12).unwrap();
            let held = |game: &mut crate::game::ServerGame<'_>| {
                game.as_guest(12, |g| {
                    g.inventory.iter().flatten().map(|s| s.count).sum::<u32>()
                })
                .unwrap()
            };
            let before = held(game);

            // The pickup delay refuses it, as `ItemEntity.playerTouch` does.
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [3.0, 64.0, 5.0],
                [0.0; 3],
                10,
            );
            let item = game
                .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                .unwrap();
            assert_eq!(guest.touch_item(game, item), Ok(0));
            assert_eq!(game.entities.dropped.len(), 1);
            assert!(item.set_no_pickup_delay(game));
            assert_eq!(guest.touch_item(game, item), Ok(5));
            assert!(game.entities.dropped.is_empty(), "the whole stack went in");
            assert_eq!(held(game), before + 5);
            assert_eq!(
                guest.touch_item(game, item),
                Err(mod_api::PickupError::Stale),
                "the item is gone"
            );

            // An orb: taken once, then `takeXpDelay` refuses the next.
            game.add_orb([3.0, 64.0, 5.0], 7);
            game.add_orb([3.0, 64.0, 5.0], 3);
            let orb = |game: &crate::game::ServerGame<'_>, i: usize| {
                mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[i].core.id).unwrap(),
                )
                .unwrap()
                .unwrap()
            };
            let (first, second) = (orb(game, 0), orb(game, 1));
            assert_eq!(guest.touch_orb(game, first), Ok(true));
            assert_eq!(game.entities.orbs.len(), 1);
            assert_eq!(guest.exp_cooldown(game), Some(2));
            assert_eq!(guest.touch_orb(game, second), Ok(false));
            assert_eq!(
                game.entities.orbs.len(),
                1,
                "the delay left it on the ground"
            );
            assert_eq!(
                guest.touch_orb(game, first),
                Err(mod_api::PickupError::Stale)
            );
        });
    }

    /// `PlayerRef::touch_item` and `touch_orb` (#6126) for the host's own player: the same
    /// pickup delay, stack, `takeXpDelay` and experience as the pass gives it.
    #[test]
    #[ignore = "daily"]
    fn the_host_player_touches_an_item_and_an_orb_through_the_game_pickup() {
        with_game(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                game.motion,
                Vec3::new(3.0, 64.0, 5.0),
            ));
            crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
            let player = game.player(123).unwrap();
            let held = |game: &crate::game::ServerGame<'_>| {
                game.inventory
                    .iter()
                    .flatten()
                    .map(|s| s.count)
                    .sum::<u32>()
            };
            let before = held(game);

            // The pickup delay refuses it, as `ItemEntity.playerTouch` does.
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [8.0, 64.0, 8.0],
                [0.0; 3],
                10,
            );
            let item = game
                .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                .unwrap();
            assert_eq!(player.touch_item(game, item), Ok(0));
            assert_eq!(game.entities.dropped.len(), 1);
            assert!(item.set_no_pickup_delay(game));
            assert_eq!(player.touch_item(game, item), Ok(5));
            assert!(game.entities.dropped.is_empty(), "the whole stack went in");
            assert_eq!(held(game), before + 5);
            assert_eq!(
                player.touch_item(game, item),
                Err(mod_api::PickupError::Stale),
                "the item is gone"
            );

            // An orb out of reach: taken once, then `takeXpDelay` refuses the next.
            game.server.xp_delay = 0;
            game.experience = Default::default();
            game.add_orb([8.0, 64.0, 8.0], 7);
            game.add_orb([8.0, 64.0, 8.0], 3);
            let orb = |game: &crate::game::ServerGame<'_>, i: usize| {
                mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[i].core.id).unwrap(),
                )
                .unwrap()
                .unwrap()
            };
            let (first, second) = (orb(game, 0), orb(game, 1));
            assert_eq!(player.touch_orb(game, first), Ok(true));
            assert_eq!(game.entities.orbs.len(), 1);
            assert_eq!(game.experience.total, 7);
            assert_eq!(player.exp_cooldown(game), Some(2));
            assert_eq!(player.touch_orb(game, second), Ok(false));
            assert_eq!(
                game.entities.orbs.len(),
                1,
                "the delay left it on the ground"
            );
            assert_eq!(game.experience.total, 7);
            assert_eq!(
                player.touch_orb(game, first),
                Err(mod_api::PickupError::Stale)
            );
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
                fixture_resident_column(&mut game.world, (0, 0));
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                let player = game.player(123).unwrap();
                game.server.xp_delay = 0;
                game.experience = Default::default();
                game.add_orb([8.0, 64.0, 8.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                assert_eq!(player.touch_orb(game, orb), Ok(false));
                assert_eq!(calls.load(Ordering::Relaxed), 1);
                assert_eq!(
                    (game.entities.orbs.len(), game.entities.orbs[0].count),
                    (1, 1)
                );
                assert_eq!(game.experience.total, 0);
                assert_eq!(player.exp_cooldown(game), Some(0));
            });
            crate::game::native_guest_turn_tests::with_guests(|game| {
                // A guest's pickup asks the mods on a server.
                game.options.dedicated = Some(Vec::new());
                fixture_resident_column(&mut game.world, (0, 0));
                let guest = game.player(12).unwrap();
                game.add_orb([3.0, 64.0, 5.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                assert_eq!(guest.touch_orb(game, orb), Ok(false));
                assert_eq!(calls.load(Ordering::Relaxed), 2);
                assert_eq!(
                    (game.entities.orbs.len(), game.entities.orbs[0].count),
                    (1, 1)
                );
                assert_eq!(guest.exp_cooldown(game), Some(0));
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
                fixture_resident_column(&mut game.world, (0, 0));
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                let player = game.player(123).unwrap();
                game.inventory.fill(stone());
                game.offhand = stone();
                game.inventory[0] = Some(ItemStack::new("minecraft:apple", 59));
                game.spawn_item(
                    ItemStack::new("minecraft:apple", 8),
                    [8.0, 64.0, 8.0],
                    [0.0; 3],
                    0,
                );
                let item = game
                    .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                    .unwrap();
                assert_eq!(player.touch_item(game, item), Ok(5));
                assert_eq!(
                    game.entities
                        .dropped
                        .iter()
                        .map(|d| d.stack.count)
                        .collect::<Vec<_>>(),
                    vec![3],
                    "what did not fit stays on the ground"
                );
                assert_eq!(game.inventory[0].as_ref().map(|s| s.count), Some(64));
                assert_eq!(probe.take(), vec![(123, 8, Some(3))]);

                // Room again, but the item is another player's.
                game.inventory[0] = None;
                assert!(item.set_target(game, Some(999)));
                assert_eq!(player.touch_item(game, item), Ok(0));
                assert_eq!(game.entities.dropped[0].stack.count, 3);
                assert!(probe.take().is_empty());

                // Anyone's again, but `item_picked_up` refuses it.
                assert!(item.set_target(game, None));
                probe.answer(mod_api::TriState::False);
                assert_eq!(player.touch_item(game, item), Ok(0));
                assert_eq!(game.entities.dropped[0].stack.count, 3);
                assert!(probe.take().is_empty());

                // A creative player with a full inventory takes the whole rest.
                probe.answer(mod_api::TriState::Default);
                game.inventory[0] = stone();
                game.creative = true;
                assert_eq!(player.touch_item(game, item), Ok(3));
                assert!(game.entities.dropped.is_empty());
                assert_eq!(probe.take(), vec![(123, 3, None)]);
            });
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let guest = game.player(12).unwrap();
                let set_first = |game: &mut crate::game::ServerGame<'_>,
                                 first: Option<ItemStack>| {
                    game.server
                        .lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(12, |g| {
                            g.inventory.fill(stone());
                            g.offhand = stone();
                            g.inventory[0] = first;
                        })
                        .unwrap();
                };
                let first = |game: &crate::game::ServerGame<'_>| {
                    let guest = game.server.lan.as_ref().unwrap().hub.guest(12).unwrap();
                    guest.inventory[0]
                        .as_ref()
                        .map(|s| (String::from(&*s.item), s.count))
                };
                set_first(game, Some(ItemStack::new("minecraft:apple", 59)));
                game.spawn_item(
                    ItemStack::new("minecraft:apple", 8),
                    [3.0, 64.0, 5.0],
                    [0.0; 3],
                    0,
                );
                let item = game
                    .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                    .unwrap();
                assert_eq!(guest.touch_item(game, item), Ok(5));
                assert_eq!(
                    game.entities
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
                assert!(item.set_target(game, Some(999)));
                assert_eq!(guest.touch_item(game, item), Ok(0));
                assert_eq!(game.entities.dropped[0].stack.count, 3);
                assert_eq!(first(game), None);
                assert!(probe.take().is_empty());

                // Anyone's again, but `item_picked_up` refuses it.
                assert!(item.set_target(game, None));
                probe.answer(mod_api::TriState::False);
                assert_eq!(guest.touch_item(game, item), Ok(0));
                assert_eq!(game.entities.dropped[0].stack.count, 3);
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
                assert_eq!(guest.touch_item(game, item), Ok(3));
                assert!(game.entities.dropped.is_empty());
                assert_eq!(probe.take(), vec![(12, 3, None)]);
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
            fixture_resident_column(&mut game.world, (0, 0));
            let (dead, living) = (game.player(12).unwrap(), game.player(13).unwrap());
            let held = |game: &crate::game::ServerGame<'_>, conn: u32| {
                let guest = game.server.lan.as_ref().unwrap().hub.guest(conn).unwrap();
                (
                    guest
                        .inventory
                        .iter()
                        .flatten()
                        .map(|s| s.count)
                        .sum::<u32>(),
                    guest.xp_total,
                )
            };
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [3.0, 64.0, 5.0],
                [0.0; 3],
                0,
            );
            game.add_orb([3.0, 64.0, 5.0], 7);
            let item = game
                .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                .unwrap();
            let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                game,
                game.entity(game.entities.orbs[0].core.id).unwrap(),
            )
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
                dead.touch_item(game, item),
                Err(mod_api::PickupError::Stale)
            );
            assert_eq!(dead.touch_orb(game, orb), Err(mod_api::PickupError::Stale));
            assert_eq!(held(game, 12), dead_before);

            let inside: Result<_, ()> = game.storage_transaction(|game, _| {
                Ok((living.touch_item(game, item), living.touch_orb(game, orb)))
            });
            assert_eq!(
                inside,
                Ok((
                    Err(mod_api::PickupError::InTransaction),
                    Err(mod_api::PickupError::InTransaction)
                ))
            );
            assert_eq!(held(game, 13), living_before);
            assert_eq!(game.entities.dropped.len(), 1);
            assert_eq!(
                (game.entities.orbs.len(), game.entities.orbs[0].count),
                (1, 1)
            );
        });
    }

    /// `PlayerRef::touch_item` and `touch_orb` (#6126) for a guest standing in another level
    /// than the one in place: `Err(OtherLevel)`, and the item and the orb stay where they are
    /// (`Player.aiStep` touches the entities of the player's own level only).
    #[test]
    #[ignore = "daily"]
    fn a_player_of_another_level_is_refused_a_touch() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            let guest = game.player(12).unwrap();
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [3.0, 64.0, 5.0],
                [0.0; 3],
                0,
            );
            game.add_orb([3.0, 64.0, 5.0], 7);
            let item = game
                .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                .unwrap();
            let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                game,
                game.entity(game.entities.orbs[0].core.id).unwrap(),
            )
            .unwrap()
            .unwrap();
            game.server
                .lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(12, |g| g.dimension = "minecraft:the_nether".to_owned())
                .unwrap();
            assert_eq!(
                guest.touch_item(game, item),
                Err(mod_api::PickupError::OtherLevel)
            );
            assert_eq!(
                guest.touch_orb(game, orb),
                Err(mod_api::PickupError::OtherLevel)
            );
            assert_eq!(game.entities.dropped[0].stack.count, 5);
            assert_eq!(
                (game.entities.orbs.len(), game.entities.orbs[0].count),
                (1, 1)
            );
        });
    }

    /// From `item_picked_up`, touches the item heard with the player stored, once, recording
    /// the answer.
    #[derive(Clone, Default)]
    struct NestedItemTouch {
        player: std::sync::Arc<std::sync::Mutex<Option<mod_api::PlayerRef>>>,
        heard: std::sync::Arc<std::sync::Mutex<Vec<Result<u32, mod_api::PickupError>>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for NestedItemTouch {
        fn item_picked_up(
            &self,
            host: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::ItemPickedUpEvent<'_>,
        ) {
            let player = self.player.lock().unwrap().take();
            if let Some(player) = player {
                let answer = player.touch_item(host, event.item);
                self.heard.lock().unwrap().push(answer);
            }
        }
    }

    /// A `touch_item` of an item from its own `item_picked_up` listener (#6126), by another
    /// guest, takes nothing (`Ok(0)`): the outer pickup by guest 12 still takes all 8 and
    /// guest 13's inventory is unchanged.
    #[test]
    #[ignore = "daily"]
    fn a_touch_from_the_items_own_pickup_listener_takes_nothing() {
        let nested = NestedItemTouch::default();
        let mods = vec![mod_api::ModEntry::new(
            "nested-item-touch",
            Box::new(nested.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let (outer, inner) = (game.player(12).unwrap(), game.player(13).unwrap());
                let held = |game: &crate::game::ServerGame<'_>, conn: u32| {
                    let guest = game.server.lan.as_ref().unwrap().hub.guest(conn).unwrap();
                    guest
                        .inventory
                        .iter()
                        .flatten()
                        .map(|s| s.count)
                        .sum::<u32>()
                };
                let (outer_before, inner_before) = (held(game, 12), held(game, 13));
                game.spawn_item(
                    ItemStack::new("minecraft:stone", 8),
                    [3.0, 64.0, 5.0],
                    [0.0; 3],
                    0,
                );
                let item = game
                    .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                    .unwrap();
                *nested.player.lock().unwrap() = Some(inner);
                assert_eq!(outer.touch_item(game, item), Ok(8));
                assert_eq!(*nested.heard.lock().unwrap(), vec![Ok(0)]);
                assert_eq!(held(game, 12), outer_before + 8);
                assert_eq!(held(game, 13), inner_before);
                assert!(game.entities.dropped.is_empty());
            });
        });
    }

    /// From `pickup_xp`, touches the orb stored with the player stored, once, recording the
    /// answer.
    #[derive(Clone, Default)]
    struct NestedOrbTouch {
        next: std::sync::Arc<
            std::sync::Mutex<Option<(mod_api::PlayerRef, mod_api::ExperienceOrbRef)>>,
        >,
        heard: std::sync::Arc<std::sync::Mutex<Vec<Result<bool, mod_api::PickupError>>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for NestedOrbTouch {
        fn pickup_xp(
            &self,
            host: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PickupXpEvent<'_>,
        ) -> mod_api::Flow {
            let next = self.next.lock().unwrap().take();
            if let Some((player, orb)) = next {
                let answer = player.touch_orb(host, orb);
                self.heard.lock().unwrap().push(answer);
            }
            mod_api::Flow::Continue
        }
    }

    /// A `pickup_xp` listener that takes another orb for the same player (#6126) starts
    /// `takeXpDelay`: the outer pickup is checked again after the listener and refused
    /// (`Ok(false)`), so the player gets the inner orb's 3 points only and the outer orb stays.
    #[test]
    #[ignore = "daily"]
    fn an_orb_taken_from_a_pickup_xp_listener_refuses_the_outer_pickup() {
        let nested = NestedOrbTouch::default();
        let mods = vec![mod_api::ModEntry::new(
            "nested-orb-touch",
            Box::new(nested.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_game(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                let player = game.player(123).unwrap();
                game.server.xp_delay = 0;
                game.experience = Default::default();
                game.add_orb([8.0, 64.0, 8.0], 7);
                game.add_orb([8.0, 64.0, 8.0], 3);
                let orb = |game: &crate::game::ServerGame<'_>, i: usize| {
                    mod_api::prelude::EntitiesServerHost::experience_orb(
                        game,
                        game.entity(game.entities.orbs[i].core.id).unwrap(),
                    )
                    .unwrap()
                    .unwrap()
                };
                let (outer, inner) = (orb(game, 0), orb(game, 1));
                *nested.next.lock().unwrap() = Some((player, inner));
                assert_eq!(player.touch_orb(game, outer), Ok(false));
                assert_eq!(*nested.heard.lock().unwrap(), vec![Ok(true)]);
                assert_eq!(game.experience.total, 3);
                assert_eq!(
                    game.entities
                        .orbs
                        .iter()
                        .map(|o| o.value)
                        .collect::<Vec<_>>(),
                    [7]
                );
                assert_eq!(player.exp_cooldown(game), Some(2));
            });
        });
    }

    /// Kills the orb stored, once, from `player_xp_change` (after Mending, before the count).
    #[derive(Clone, Default)]
    struct KillOrbOnXp(std::sync::Arc<std::sync::Mutex<Option<mod_api::ExperienceOrbRef>>>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for KillOrbOnXp {
        fn player_xp_change(
            &self,
            host: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PlayerXpChangeEvent<'_>,
        ) -> mod_api::Flow {
            let orb = self.0.lock().unwrap().take();
            if let Some(orb) = orb {
                assert_eq!(orb.entity().kill(host), Ok(true));
            }
            mod_api::Flow::Continue
        }
    }

    /// `touch_orb` (#6126) is `Ok(true)` once the pickup committed: a `player_xp_change`
    /// listener that removes the orb after its points were given does not turn it into a
    /// refusal, and the guest keeps the 7 points and the delay. A guest's: `xp_change` asks the
    /// mods for the player whose turn it is (`lan_acting_uuid`), which the host's own player
    /// outside a turn is not.
    #[test]
    #[ignore = "daily"]
    fn an_orb_removed_after_its_points_were_given_still_counts_as_taken() {
        let kill = KillOrbOnXp::default();
        let mods = vec![mod_api::ModEntry::new(
            "kill-orb-on-xp",
            Box::new(kill.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let guest = game.player(12).unwrap();
                let xp = |game: &crate::game::ServerGame<'_>| {
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(12)
                        .unwrap()
                        .xp_total
                };
                let before = xp(game);
                game.add_orb([3.0, 64.0, 5.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                *kill.0.lock().unwrap() = Some(orb);
                assert_eq!(guest.touch_orb(game, orb), Ok(true));
                assert!(kill.0.lock().unwrap().is_none(), "the listener ran");
                assert_eq!(xp(game), before + 7);
                assert_eq!(guest.exp_cooldown(game), Some(2));
            });
        });
    }

    /// Edits each `item_picked_up_post`: `1` claims all of it fit (`remaining = None`), `2`
    /// discards the item.
    #[derive(Clone, Default)]
    struct PostEdit(std::sync::Arc<std::sync::Mutex<u8>>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for PostEdit {
        fn item_picked_up_post(
            &self,
            host: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::ItemPickedUpPostEvent<'_>,
        ) {
            let mode = *self.0.lock().unwrap();
            match mode {
                1 => *event.remaining = None,
                2 => assert_eq!(event.item.entity().kill(host), Ok(true)),
                _ => {}
            }
        }
    }

    /// `PlayerRef::touch_item` (#6126) answers what `Inventory.add` took, 5 of 8 apples,
    /// whatever an `item_picked_up_post` listener then does with the rest: one claiming all of
    /// it fit and one discarding the item, for the host's own player, and the discard for a
    /// guest.
    #[test]
    #[ignore = "daily"]
    fn touch_item_answers_what_the_inventory_took_whatever_a_post_listener_does() {
        let edit = PostEdit::default();
        let mods = vec![mod_api::ModEntry::new("post-edit", Box::new(edit.clone()))].into();
        let stone = || Some(ItemStack::new("minecraft:stone", 64));
        mod_platform::testing::with_mods(mods, || {
            with_game(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                let player = game.player(123).unwrap();
                for mode in [1, 2] {
                    *edit.0.lock().unwrap() = mode;
                    game.inventory.fill(stone());
                    game.offhand = stone();
                    game.inventory[0] = Some(ItemStack::new("minecraft:apple", 59));
                    game.spawn_item(
                        ItemStack::new("minecraft:apple", 8),
                        [8.0, 64.0, 8.0],
                        [0.0; 3],
                        0,
                    );
                    let id = game
                        .entities
                        .dropped
                        .iter()
                        .find(|d| d.stack.count == 8)
                        .unwrap()
                        .core
                        .id;
                    let item = game.item_entity(game.entity(id).unwrap()).unwrap();
                    assert_eq!(player.touch_item(game, item), Ok(5), "post edit {mode}");
                    assert_eq!(game.inventory[0].as_ref().map(|s| s.count), Some(64));
                }
            });
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let guest = game.player(12).unwrap();
                *edit.0.lock().unwrap() = 2;
                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(12, |g| {
                        g.inventory.fill(stone());
                        g.offhand = stone();
                        g.inventory[0] = Some(ItemStack::new("minecraft:apple", 59));
                    })
                    .unwrap();
                game.spawn_item(
                    ItemStack::new("minecraft:apple", 8),
                    [3.0, 64.0, 5.0],
                    [0.0; 3],
                    0,
                );
                let item = game
                    .item_entity(game.entity(game.entities.dropped[0].core.id).unwrap())
                    .unwrap();
                assert_eq!(guest.touch_item(game, item), Ok(5));
                let first = game
                    .server
                    .lan
                    .as_ref()
                    .unwrap()
                    .hub
                    .guest(12)
                    .unwrap()
                    .inventory[0]
                    .as_ref()
                    .map(|s| s.count);
                assert_eq!(first, Some(64));
            });
        });
    }

    /// Records each `player_exp_cooldown_change` as (player, ticks).
    #[derive(Clone, Default)]
    struct CooldownProbe(std::sync::Arc<std::sync::Mutex<Vec<(u128, u32)>>>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for CooldownProbe {
        fn player_exp_cooldown_change(
            &self,
            _: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::PlayerExpCooldownChangeEvent<'_>,
        ) {
            self.0.lock().unwrap().push((event.player, event.ticks));
        }
    }

    /// `touch_orb` (#6305 follow-up) tells `player_exp_cooldown_change` of the delay it sets,
    /// for the host's own player as for a guest, and queues no positional pickup sound: the take
    /// packet is the sound (`ClientPacketListener.handleTakeItemEntity` plays it).
    #[test]
    #[ignore = "daily"]
    fn an_orb_touch_tells_the_cooldown_and_leaves_the_sound_to_the_take() {
        let probe = CooldownProbe::default();
        let mods = vec![mod_api::ModEntry::new(
            "cooldown-probe",
            Box::new(probe.clone()),
        )]
        .into();
        let sound = "minecraft:entity.experience_orb.pickup";
        mod_platform::testing::with_mods(mods, || {
            with_game(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                let player = game.player(123).unwrap();
                game.server.xp_delay = 0;
                game.add_orb([8.0, 64.0, 8.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                assert_eq!(player.touch_orb(game, orb), Ok(true));
                assert_eq!(*probe.0.lock().unwrap(), vec![(123, 2)]);
                assert_eq!(game.test_positional_sound_count(sound), None);
            });
            probe.0.lock().unwrap().clear();
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let guest = game.player(12).unwrap();
                game.add_orb([3.0, 64.0, 5.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                assert_eq!(guest.touch_orb(game, orb), Ok(true));
                assert_eq!(*probe.0.lock().unwrap(), vec![(12, 2)]);
                assert_eq!(game.test_positional_sound_count(sound), None);
            });
        });
    }

    /// `touch_orb` (#6305 follow-up) of an orb of a parked level, by a guest in the level in
    /// place: `Err(Stale)`, and neither the orb nor the guest's experience or delay changes.
    #[test]
    #[ignore = "daily"]
    fn a_touch_of_a_parked_levels_orb_is_stale() {
        use sunrise_gameplay_common::game::Dim;
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            let guest = game.player(12).unwrap();
            game.enter_level(Dim::Nether).unwrap();
            fixture_resident_column(&mut game.world, (0, 0));
            game.add_orb([3.0, 64.0, 5.0], 7);
            let id = game.entities.orbs[0].core.id;
            let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                game,
                game.entity(id).unwrap(),
            )
            .unwrap()
            .unwrap();
            game.enter_level(Dim::Overworld).unwrap();
            let state = |game: &crate::game::ServerGame<'_>| {
                let g = game.server.lan.as_ref().unwrap().hub.guest(12).unwrap();
                (
                    g.xp_total,
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .play
                        .get(&12)
                        .map(|p| p.xp_delay),
                )
            };
            let before = state(game);
            assert_eq!(guest.touch_orb(game, orb), Err(mod_api::PickupError::Stale));
            assert_eq!(state(game), before);
            assert!(game.entities.orbs.iter().all(|o| o.core.id != id));
            let parked = |game: &crate::game::ServerGame<'_>| {
                game.server
                    .levels
                    .0
                    .parked
                    .values()
                    .flat_map(|level| level.entities.orbs.iter())
                    .find(|o| o.core.id == id)
                    .map(|o| (o.value, o.count))
            };
            assert_eq!(parked(game), Some((7, 1)), "the parked orb is whole");
        });
    }

    /// From `pickup_xp`, touches the orb heard with the stored player, every time, counting the
    /// calls and recording the answers.
    #[derive(Clone, Default)]
    struct SameOrbTouch {
        player: std::sync::Arc<std::sync::Mutex<Option<mod_api::PlayerRef>>>,
        heard: std::sync::Arc<std::sync::Mutex<Vec<Result<bool, mod_api::PickupError>>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for SameOrbTouch {
        fn pickup_xp(
            &self,
            host: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::PickupXpEvent<'_>,
        ) -> mod_api::Flow {
            let player = *self.player.lock().unwrap();
            if let Some(player) = player {
                let answer = player.touch_orb(host, event.orb);
                self.heard.lock().unwrap().push(answer);
            }
            mod_api::Flow::Continue
        }
    }

    /// A `pickup_xp` listener that touches the same orb for the same player (#6305 follow-up)
    /// does not call itself again: the inner touch is `Ok(false)` without firing `pickup_xp`,
    /// and the outer pickup takes the orb once (7 points, delay 2).
    #[test]
    #[ignore = "daily"]
    fn a_pickup_xp_listener_touching_the_same_orb_does_not_recurse() {
        let same = SameOrbTouch::default();
        let mods = vec![mod_api::ModEntry::new(
            "same-orb-touch",
            Box::new(same.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_game(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::new(3.0, 64.0, 5.0),
                ));
                crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                let player = game.player(123).unwrap();
                game.server.xp_delay = 0;
                game.experience = Default::default();
                game.add_orb([8.0, 64.0, 8.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                *same.player.lock().unwrap() = Some(player);
                assert_eq!(player.touch_orb(game, orb), Ok(true));
                assert_eq!(*same.heard.lock().unwrap(), vec![Ok(false)]);
                assert_eq!(game.experience.total, 7);
                assert!(game.entities.orbs.is_empty());
                assert_eq!(player.exp_cooldown(game), Some(2));
            });
        });
    }

    /// `1` replaces the stack in `item_picked_up` with 3 stone; `2` discards the item in
    /// `item_picked_up_post`.
    #[derive(Clone, Default)]
    struct ShownEdit(std::sync::Arc<std::sync::Mutex<u8>>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for ShownEdit {
        fn item_picked_up(
            &self,
            host: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::ItemPickedUpEvent<'_>,
        ) {
            let mode = *self.0.lock().unwrap();
            if mode == 1 {
                let stone = sunrise_gameplay_common::game::api_values::test_snapshot(
                    &ItemStack::new("minecraft:stone", 3),
                );
                assert_eq!(event.item.set_stack(host, Some(stone)), Ok(true));
            }
        }
        fn item_picked_up_post(
            &self,
            host: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::ItemPickedUpPostEvent<'_>,
        ) {
            let mode = *self.0.lock().unwrap();
            if mode == 2 {
                assert_eq!(event.item.entity().kill(host), Ok(true));
            }
        }
    }

    /// The take a `touch_item` sends (#6305 follow-up), apart from what it answers, as guest 13,
    /// tracking the item 200 blocks away, receives it: 8 apples that all fit go to guest 12 with
    /// a take of 8; a Pre replacement the ground keeps (3 stone) sends none, so the client keeps
    /// the replacement it tracks, though the inventory took the 8 apples; a Post discard sends
    /// none, as `item_picked_up_post` documents.
    #[test]
    #[ignore = "daily"]
    fn a_touch_shows_no_take_for_a_kept_replacement_or_a_post_discard() {
        let edit = ShownEdit::default();
        let mods = vec![mod_api::ModEntry::new("shown-edit", Box::new(edit.clone()))].into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let collector = game.player(12).unwrap();
                let (_rx12, rx13, id12) = observers(game);
                for (mode, shown) in [(0, 8), (1, 0), (2, 0)] {
                    *edit.0.lock().unwrap() = mode;
                    let hub = &mut game.server.lan.as_mut().unwrap().hub;
                    hub.update_guest(12, |g| g.inventory.fill(None)).unwrap();
                    game.spawn_item(
                        ItemStack::new("minecraft:apple", 8),
                        [3.0, 64.0, 5.0],
                        [0.0; 3],
                        0,
                    );
                    let id = game
                        .entities
                        .dropped
                        .iter()
                        .find(|d| &*d.stack.item == "minecraft:apple")
                        .unwrap()
                        .core
                        .id;
                    track_entity(game, id, "minecraft:item");
                    let item = game.item_entity(game.entity(id).unwrap()).unwrap();
                    assert_eq!(collector.touch_item(game, item), Ok(8), "mode {mode}");
                    let takes = if shown > 0 {
                        vec![(id as i32, id12, shown)]
                    } else {
                        Vec::new()
                    };
                    assert_eq!(
                        takes_and_sounds(&received(&rx13)),
                        (takes, 0),
                        "mode {mode}"
                    );
                    if mode == 1 {
                        let kept = game
                            .entities
                            .dropped
                            .iter()
                            .find(|d| d.core.id == id)
                            .map(|d| (String::from(&*d.stack.item), d.stack.count));
                        assert_eq!(kept, Some(("minecraft:stone".to_owned(), 3)));
                        let left = game
                            .entities
                            .dropped
                            .iter()
                            .position(|d| d.core.id == id)
                            .unwrap();
                        game.remove_dropped(left);
                    }
                }
            });
        });
    }

    /// The packets a guest's channel got, decoded.
    fn received(
        rx: &std::sync::mpsc::Receiver<sunrise_sim::lan::Out>,
    ) -> Vec<sunrise_protocol::packets::play::Clientbound> {
        rx.try_iter()
            .flat_map(|out| match out {
                sunrise_sim::lan::Out::Packet(body) => vec![body],
                sunrise_sim::lan::Out::Packets(bodies) => bodies,
                _ => Vec::new(),
            })
            .filter_map(|body| {
                let mut reader = sunrise_protocol::buf::Reader::new(&body);
                let id = reader.varint().unwrap();
                sunrise_protocol::packets::play::Clientbound::decode(id, reader.rest()).ok()
            })
            .collect()
    }

    /// The takes among `packets`, as (item, collector, amount), and how many sound packets.
    fn takes_and_sounds(
        packets: &[sunrise_protocol::packets::play::Clientbound],
    ) -> (Vec<(i32, i32, i32)>, usize) {
        use sunrise_protocol::packets::play::Clientbound as C;
        let takes = packets
            .iter()
            .filter_map(|p| match p {
                C::TakeItemEntity(t) => Some((t.item, t.player, t.amount)),
                _ => None,
            })
            .collect();
        let sounds = packets
            .iter()
            .filter(|p| matches!(p, C::Sound(_) | C::SoundEntity(_)))
            .count();
        (takes, sounds)
    }

    /// What the receiving clients get (#6305 follow-up): guest 12 collects and guest 13, 200
    /// blocks away (past the 64 of a near broadcast) but tracking the entities, observes. A
    /// `touch_item` of 5 stone, a `touch_orb` and the guests' own orb pass each send one take to
    /// both, with the collector's id and the amount (`LivingEntity.take` through
    /// `ServerChunkCache.sendToTrackingPlayers`), and no sound packet, also after the tick's
    /// sounds are flushed: the take is the sound (`ClientPacketListener.handleTakeItemEntity`).
    #[test]
    #[ignore = "daily"]
    fn every_take_reaches_the_collector_and_a_far_tracking_observer_without_a_second_sound() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            let collector = game.player(12).unwrap();
            let (tx12, rx12) = std::sync::mpsc::channel();
            let (tx13, rx13) = std::sync::mpsc::channel();
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [3.0, 64.0, 5.0],
                [0.0; 3],
                0,
            );
            let item_id = game.entities.dropped[0].core.id;
            game.add_orb([3.0, 64.0, 5.0], 7);
            game.add_orb([3.0, 64.0, 5.0], 3);
            let (first_orb, second_orb) =
                (game.entities.orbs[0].core.id, game.entities.orbs[1].core.id);
            let track = |g: &mut sunrise_sim::lan::guest::Guest| {
                g.placed = true;
                g.tracker.track_for_test(item_id as i32, "minecraft:item");
                for orb in [first_orb, second_orb] {
                    g.tracker
                        .track_for_test(orb as i32, "minecraft:experience_orb");
                }
            };
            let hub = &mut game.server.lan.as_mut().unwrap().hub;
            hub.update_guest(12, |g| {
                track(g);
                g.position = [3.0, 64.0, 5.0];
                g.sender = sunrise_sim::lan::PlayerSender::new(tx12, Default::default());
            })
            .unwrap();
            hub.update_guest(13, |g| {
                track(g);
                g.position = [200.0, 64.0, 5.0];
                g.sender = sunrise_sim::lan::PlayerSender::new(tx13, Default::default());
            })
            .unwrap();
            let id12 = game
                .server
                .lan
                .as_ref()
                .unwrap()
                .hub
                .guest(12)
                .unwrap()
                .entity_id;
            let both = |game: &mut crate::game::ServerGame<'_>| {
                game.lan_broadcast_effects();
                (
                    takes_and_sounds(&received(&rx12)),
                    takes_and_sounds(&received(&rx13)),
                )
            };

            let item = game.item_entity(game.entity(item_id).unwrap()).unwrap();
            assert_eq!(collector.touch_item(game, item), Ok(5));
            let seen = (vec![(item_id as i32, id12, 5)], 0);
            assert_eq!(both(game), (seen.clone(), seen), "touch_item");

            let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                game,
                game.entity(first_orb).unwrap(),
            )
            .unwrap()
            .unwrap();
            assert_eq!(collector.touch_orb(game, orb), Ok(true));
            let seen = (vec![(first_orb as i32, id12, 1)], 0);
            assert_eq!(both(game), (seen.clone(), seen), "touch_orb");

            // The guests' pass, its delay run out: the other orb, the one left in reach.
            game.server
                .lan
                .as_mut()
                .unwrap()
                .play
                .entry(12)
                .or_default()
                .xp_delay = 0;
            let gi = game
                .server
                .lan
                .as_ref()
                .unwrap()
                .hub
                .guests
                .connection_index(12)
                .unwrap();
            game.guest_orbs(gi);
            let seen = (vec![(second_orb as i32, id12, 1)], 0);
            assert_eq!(both(game), (seen.clone(), seen), "the guests' orb pass");

            // The guests' item pass: its take is tracked too, not a broadcast near the collector.
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [3.0, 64.0, 5.0],
                [0.0; 3],
                0,
            );
            let passed = game.entities.dropped.last().unwrap().core.id;
            track_entity(game, passed, "minecraft:item");
            game.guest_pickups(gi);
            let seen = (vec![(passed as i32, id12, 5)], 0);
            assert_eq!(both(game), (seen.clone(), seen), "the guests' item pass");
        });
    }

    /// From `player_exp_cooldown_change`, touches the stored orb with the stored player, once,
    /// recording the answer.
    #[derive(Clone, Default)]
    struct TouchOnCooldown {
        next: std::sync::Arc<
            std::sync::Mutex<Option<(mod_api::PlayerRef, mod_api::ExperienceOrbRef)>>,
        >,
        heard: std::sync::Arc<std::sync::Mutex<Vec<Result<bool, mod_api::PickupError>>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for TouchOnCooldown {
        fn player_exp_cooldown_change(
            &self,
            host: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PlayerExpCooldownChangeEvent<'_>,
        ) {
            let next = self.next.lock().unwrap().take();
            if let Some((player, orb)) = next {
                let answer = player.touch_orb(host, orb);
                self.heard.lock().unwrap().push(answer);
            }
        }
    }

    /// One orb count gives its value once (#6305 follow-up): guest 12's `touch_orb` of a
    /// one-count 7-point orb fires `player_exp_cooldown_change`, whose listener has guest 13
    /// touch the same orb while the first pickup commits. That touch is `Ok(false)`: guest 13
    /// gets nothing, guest 12 the 7 points, and the orb is gone.
    #[test]
    #[ignore = "daily"]
    fn an_orb_being_taken_cannot_be_taken_again_from_its_cooldown_notice() {
        let nested = TouchOnCooldown::default();
        let mods = vec![mod_api::ModEntry::new(
            "touch-on-cooldown",
            Box::new(nested.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let (first, second) = (game.player(12).unwrap(), game.player(13).unwrap());
                let xp = |game: &crate::game::ServerGame<'_>, conn: u32| {
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(conn)
                        .unwrap()
                        .xp_total
                };
                let (first_before, second_before) = (xp(game, 12), xp(game, 13));
                game.add_orb([3.0, 64.0, 5.0], 7);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(game.entities.orbs[0].core.id).unwrap(),
                )
                .unwrap()
                .unwrap();
                *nested.next.lock().unwrap() = Some((second, orb));
                assert_eq!(first.touch_orb(game, orb), Ok(true));
                assert_eq!(*nested.heard.lock().unwrap(), vec![Ok(false)]);
                assert_eq!(xp(game, 12), first_before + 7);
                assert_eq!(xp(game, 13), second_before);
                assert!(game.entities.orbs.is_empty());
            });
        });
    }

    /// From `player_exp_cooldown_change`, once: kills the stored orb.
    #[derive(Clone, Default)]
    struct KillOnCooldown(std::sync::Arc<std::sync::Mutex<Option<mod_api::ExperienceOrbRef>>>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for KillOnCooldown {
        fn player_exp_cooldown_change(
            &self,
            host: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PlayerExpCooldownChangeEvent<'_>,
        ) {
            let orb = self.0.lock().unwrap().take();
            if let Some(orb) = orb {
                assert_eq!(orb.entity().kill(host), Ok(true));
            }
        }
    }

    /// `LivingEntity.take` sends only `if (!entity.isRemoved())` (#6305 follow-up): guest 12's
    /// `touch_orb` of a one-count 7-point orb fires `player_exp_cooldown_change`, whose listener
    /// kills the orb before the take. Neither tracking guest gets a take or a sound. The pickup
    /// has committed, so it answers `Ok(true)` and guest 12 still gets the 7 points; the orb is
    /// gone.
    #[test]
    #[ignore = "daily"]
    fn a_cooldown_listener_that_discards_the_orb_gets_no_take_sent() {
        let probe = KillOnCooldown::default();
        let mods = vec![mod_api::ModEntry::new(
            "kill-on-cooldown",
            Box::new(probe.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let collector = game.player(12).unwrap();
                let (rx12, rx13, _) = observers(game);
                game.add_orb([3.0, 64.0, 5.0], 7);
                let orb_id = game.entities.orbs[0].core.id;
                track_entity(game, orb_id, "minecraft:experience_orb");
                let xp = |game: &crate::game::ServerGame<'_>| {
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(12)
                        .unwrap()
                        .xp_total
                };
                let before = xp(game);
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(orb_id).unwrap(),
                )
                .unwrap()
                .unwrap();
                *probe.0.lock().unwrap() = Some(orb);
                assert_eq!(collector.touch_orb(game, orb), Ok(true));
                assert!(probe.0.lock().unwrap().is_none(), "the listener ran");
                game.native_removals_flush();
                game.lan_broadcast_effects();
                let none = (Vec::new(), 0);
                assert_eq!(
                    (
                        takes_and_sounds(&received(&rx12)),
                        takes_and_sounds(&received(&rx13))
                    ),
                    (none.clone(), none)
                );
                assert_eq!(xp(game), before + 7);
                assert!(game.entities.orbs.is_empty());
            });
        });
    }

    /// Guest 12, the collector, at (3, 64, 5), and guest 13, 200 blocks away (past the 64 of a
    /// near broadcast), both placed: their channels, and guest 12's entity id.
    fn observers(
        game: &mut crate::game::ServerGame<'_>,
    ) -> (
        std::sync::mpsc::Receiver<sunrise_sim::lan::Out>,
        std::sync::mpsc::Receiver<sunrise_sim::lan::Out>,
        i32,
    ) {
        let (tx12, rx12) = std::sync::mpsc::channel();
        let (tx13, rx13) = std::sync::mpsc::channel();
        let hub = &mut game.server.lan.as_mut().unwrap().hub;
        hub.update_guest(12, |g| {
            g.placed = true;
            g.position = [3.0, 64.0, 5.0];
            g.sender = sunrise_sim::lan::PlayerSender::new(tx12, Default::default());
        })
        .unwrap();
        hub.update_guest(13, |g| {
            g.placed = true;
            g.position = [200.0, 64.0, 5.0];
            g.sender = sunrise_sim::lan::PlayerSender::new(tx13, Default::default());
        })
        .unwrap();
        let id12 = hub.guest(12).unwrap().entity_id;
        (rx12, rx13, id12)
    }

    /// Guests 12 and 13 track the entity `id` of type `kind`, as a tracking pass pairs it.
    fn track_entity(game: &mut crate::game::ServerGame<'_>, id: u32, kind: &str) {
        let hub = &mut game.server.lan.as_mut().unwrap().hub;
        for conn in [12, 13] {
            hub.update_guest(conn, |g| g.tracker.track_for_test(id as i32, kind))
                .unwrap();
        }
    }

    /// Hears `pickup_xp`, counting the calls, and changes nothing.
    struct CountOrbs(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for CountOrbs {
        fn pickup_xp(
            &self,
            _: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PickupXpEvent<'_>,
        ) -> mod_api::Flow {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            mod_api::Flow::Continue
        }
    }

    /// The host's own orb pass (#6305 follow-up), with no `pickup_xp` listener and with one:
    /// `ExperienceOrb.playerTouch`'s `LivingEntity.take` goes to both tracking guests, one
    /// `(orb, host entity 20, 1)` each, wherever they stand, and no sound packet goes besides,
    /// also after the tick's sounds are flushed.
    #[test]
    #[ignore = "daily"]
    fn the_host_orb_pass_sends_its_take_to_every_tracking_guest_with_or_without_a_listener() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        for listener in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let mods: mod_api::Mods = if listener {
                vec![mod_api::ModEntry::new(
                    "count-orbs",
                    Box::new(CountOrbs(Arc::clone(&calls))),
                )]
            } else {
                Vec::new()
            }
            .into();
            mod_platform::testing::with_mods(mods, || {
                crate::game::native_guest_turn_tests::with_guests(|game| {
                    fixture_resident_column(&mut game.world, (0, 0));
                    game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                        game.motion,
                        Vec3::new(8.5, 64.0, 8.5),
                    ));
                    crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
                    game.server.xp_delay = 0;
                    game.add_orb([8.5, 64.0, 8.5], 7);
                    game.entities.orbs[0].core.position = Vec3::new(8.5, 64.0, 8.5);
                    let orb = game.entities.orbs[0].core.id;
                    let (rx12, rx13, _) = observers(game);
                    track_entity(game, orb, "minecraft:experience_orb");
                    game.tick_experience();
                    game.lan_broadcast_effects();
                    let seen = (vec![(orb as i32, 20, 1)], 0);
                    assert_eq!(
                        (
                            takes_and_sounds(&received(&rx12)),
                            takes_and_sounds(&received(&rx13))
                        ),
                        (seen.clone(), seen),
                        "listener {listener}"
                    );
                    assert!(game.entities.orbs.is_empty(), "listener {listener}");
                    assert_eq!(game.server.xp_delay, 2, "listener {listener}");
                });
            });
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(listener));
        }
    }

    /// The host's own item pass (#6305 follow-up), as `touch_item`: `ItemEntity.playerTouch`'s
    /// `LivingEntity.take(this, orgCount)` goes to both tracking guests, one
    /// `(item, host entity 20, 5)` each, wherever they stand, and no sound packet goes besides,
    /// also after the tick's sounds are flushed. The item is gone.
    #[test]
    #[ignore = "daily"]
    fn the_host_item_pass_sends_its_take_to_every_tracking_guest() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                game.motion,
                Vec3::new(8.5, 64.0, 8.5),
            ));
            crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
            game.inventory.fill(None);
            game.spawn_item(
                ItemStack::new("minecraft:stone", 5),
                [8.5, 64.0, 8.5],
                [0.0; 3],
                0,
            );
            let item_id = game.entities.dropped[0].core.id;
            let (rx12, rx13, _) = observers(game);
            track_entity(game, item_id, "minecraft:item");
            game.server.ticked_entities_through = u32::MAX;
            let dimension = game.dim.id();
            sunrise_sim::block_contact::in_level(
                sunrise_sim::parallel::TickThread::mint(),
                Some(dimension),
                || game.tick_items(),
            );
            game.lan_broadcast_effects();
            let seen = (vec![(item_id as i32, 20, 5)], 0);
            assert_eq!(
                (
                    takes_and_sounds(&received(&rx12)),
                    takes_and_sounds(&received(&rx13))
                ),
                (seen.clone(), seen)
            );
            assert!(game.entities.dropped.iter().all(|d| d.core.id != item_id));
        });
    }

    /// A guest's trident pickup (#6305 follow-up): `AbstractArrow.playerTouch`'s
    /// `LivingEntity.take(this, 1)` goes through `ServerChunkCache.sendToTrackingPlayers`, so
    /// guest 13, 200 blocks away (past the 64 of a near broadcast) but tracking the trident, gets
    /// the take `(trident, guest 12, 1)` as guest 12 does, and no sound packet goes besides.
    #[test]
    #[ignore = "daily"]
    fn a_guests_trident_pickup_sends_its_take_to_every_tracking_guest() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            let (rx12, rx13, id12) = observers(game);
            let mut trident = sunrise_sim::thrown_trident::ThrownTrident::remote(
                4321,
                Vec3::new(3.0, 64.0, 5.0),
                0.0,
                0.0,
            );
            trident.pickup = sunrise_sim::entities::arrows::Pickup::Allowed;
            track_entity(game, trident.core.id, "minecraft:trident");
            let by = crate::game::server_side::trident::Catcher {
                guest: Some(12),
                id: id12,
                feet: Vec3::new(3.0, 64.0, 5.0),
                eye: Vec3::new(3.0, 65.62, 5.0),
                touches: true,
                creative: false,
                uuid: None,
            };
            assert!(game.trident_taken(&trident, &by));
            game.lan_broadcast_effects();
            let seen = (vec![(trident.core.id as i32, id12, 1)], 0);
            assert_eq!(
                (
                    takes_and_sounds(&received(&rx12)),
                    takes_and_sounds(&received(&rx13))
                ),
                (seen.clone(), seen)
            );
        });
    }

    /// A partial pickup's take carries the count before `Inventory.add` (#6305 follow-up), as
    /// `ItemEntity.playerTouch`'s `LivingEntity.take(this, orgCount)`: guest 12 has room for 5 of
    /// 8 stone, `touch_item` answers 5, 3 stay on the ground, and both tracking guests get a take
    /// of 8. The statistic counts 8 too (`awardStat(ITEM_PICKED_UP, orgCount)`).
    #[test]
    #[ignore = "daily"]
    fn a_partial_touch_shows_the_count_before_the_inventory_took_it() {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            fixture_resident_column(&mut game.world, (0, 0));
            let collector = game.player(12).unwrap();
            let (rx12, rx13, id12) = observers(game);
            let hub = &mut game.server.lan.as_mut().unwrap().hub;
            hub.update_guest(12, |g| {
                for slot in g.inventory.iter_mut() {
                    *slot = Some(ItemStack::new("minecraft:dirt", 64));
                }
                g.inventory[0] = Some(ItemStack::new("minecraft:stone", 59));
            })
            .unwrap();
            game.spawn_item(
                ItemStack::new("minecraft:stone", 8),
                [3.0, 64.0, 5.0],
                [0.0; 3],
                0,
            );
            let item_id = game.entities.dropped[0].core.id;
            track_entity(game, item_id, "minecraft:item");
            let picked_up = |game: &crate::game::ServerGame<'_>| {
                game.server
                    .lan
                    .as_ref()
                    .unwrap()
                    .play
                    .get(&12)
                    .map_or(0, |p| p.stats.get("picked_up", "minecraft:stone"))
            };
            let stat_before = picked_up(game);
            let item = game.item_entity(game.entity(item_id).unwrap()).unwrap();
            assert_eq!(collector.touch_item(game, item), Ok(5));
            assert_eq!(game.entities.dropped[0].stack.count, 3);
            assert_eq!(picked_up(game) - stat_before, 8);
            let seen = (vec![(item_id as i32, id12, 8)], 0);
            assert_eq!(
                (
                    takes_and_sounds(&received(&rx12)),
                    takes_and_sounds(&received(&rx13))
                ),
                (seen.clone(), seen)
            );
        });
    }

    /// Takes as `takes_and_sounds` lists them: (entity, collector, amount).
    type Takes = Vec<(i32, i32, i32)>;

    /// At each `entity_leave_level`, the takes guest 13's channel got by then, by entity.
    #[derive(Clone, Default)]
    struct TakesAtLeave {
        rx: std::sync::Arc<
            std::sync::Mutex<Option<std::sync::mpsc::Receiver<sunrise_sim::lan::Out>>>,
        >,
        seen: std::sync::Arc<std::sync::Mutex<Vec<(u32, Takes)>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for TakesAtLeave {
        fn entity_leave_level(
            &self,
            _: mod_api::HostSide<'_>,
            event: &mut mod_api::EntityLeaveLevelEvent<'_>,
        ) {
            let rx = self.rx.lock().unwrap();
            if let Some(rx) = rx.as_ref() {
                let (takes, _) = takes_and_sounds(&received(rx));
                self.seen.lock().unwrap().push((event.entity, takes));
            }
        }
    }

    /// The take goes out before the entity leaves (#6305 follow-up), as `ItemEntity.playerTouch`
    /// and `ExperienceOrb.playerTouch` call `LivingEntity.take` before `discard`: when
    /// `entity_leave_level` hears the item guest 12 took whole, and then the one-count orb,
    /// tracking guest 13 already has the take of each.
    #[test]
    #[ignore = "daily"]
    fn a_take_reaches_the_tracking_guests_before_the_entity_leaves() {
        let probe = TakesAtLeave::default();
        let mods = vec![mod_api::ModEntry::new(
            "takes-at-leave",
            Box::new(probe.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_guest_turn_tests::with_guests(|game| {
                fixture_resident_column(&mut game.world, (0, 0));
                let collector = game.player(12).unwrap();
                game.spawn_item(
                    ItemStack::new("minecraft:stone", 5),
                    [3.0, 64.0, 5.0],
                    [0.0; 3],
                    0,
                );
                let item_id = game.entities.dropped[0].core.id;
                game.add_orb([3.0, 64.0, 5.0], 7);
                let orb_id = game.entities.orbs[0].core.id;
                let (_rx12, rx13, id12) = observers(game);
                track_entity(game, item_id, "minecraft:item");
                track_entity(game, orb_id, "minecraft:experience_orb");
                *probe.rx.lock().unwrap() = Some(rx13);

                let item = game.item_entity(game.entity(item_id).unwrap()).unwrap();
                assert_eq!(collector.touch_item(game, item), Ok(5));
                let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                    game,
                    game.entity(orb_id).unwrap(),
                )
                .unwrap()
                .unwrap();
                assert_eq!(collector.touch_orb(game, orb), Ok(true));
                assert_eq!(
                    *probe.seen.lock().unwrap(),
                    vec![
                        (item_id, vec![(item_id as i32, id12, 5)]),
                        (orb_id, vec![(orb_id as i32, id12, 1)]),
                    ]
                );
            });
        });
    }

    /// From `player_item_mend`, once: touches the stored orb with the stored player, recording
    /// the answer, or kills it. Records every `entity_leave_level`.
    #[derive(Clone, Default)]
    struct MendProbe {
        touch: std::sync::Arc<
            std::sync::Mutex<Option<(mod_api::PlayerRef, mod_api::ExperienceOrbRef)>>,
        >,
        kill: std::sync::Arc<std::sync::Mutex<Option<mod_api::ExperienceOrbRef>>>,
        heard: std::sync::Arc<std::sync::Mutex<Vec<Result<bool, mod_api::PickupError>>>>,
        left: std::sync::Arc<std::sync::Mutex<Vec<u32>>>,
    }
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for MendProbe {
        fn player_item_mend(
            &self,
            host: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::PlayerItemMendEvent<'_>,
        ) {
            let touch = self.touch.lock().unwrap().take();
            if let Some((player, orb)) = touch {
                let answer = player.touch_orb(host, orb);
                self.heard.lock().unwrap().push(answer);
            }
            let kill = self.kill.lock().unwrap().take();
            if let Some(orb) = kill {
                assert_eq!(orb.entity().kill(host), Ok(true));
            }
        }
        fn entity_leave_level(
            &self,
            _: mod_api::HostSide<'_>,
            event: &mut mod_api::EntityLeaveLevelEvent<'_>,
        ) {
            self.left.lock().unwrap().push(event.entity);
        }
    }

    /// One orb count gives its value once through Mending's callback too (#6305 follow-up), on
    /// the pass with no `pickup_xp` listener: guest 12's own orb pass takes a one-count 7-point
    /// orb with a Mending pickaxe (100 damage) in hand. A `player_item_mend` listener that has
    /// guest 13 touch the same orb gets `Ok(false)` and guest 13 nothing; one that kills the orb
    /// sees it leave once, not again from the pass. The pickaxe is repaired by 14 both times.
    #[test]
    #[ignore = "daily"]
    fn a_mending_listener_cannot_take_or_remove_again_the_orb_being_taken() {
        let probe = MendProbe::default();
        let mods = vec![mod_api::ModEntry::new(
            "mend-probe",
            Box::new(probe.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            for kill in [false, true] {
                crate::game::native_guest_turn_tests::with_guests(|game| {
                    // The Mending notice is a server's.
                    game.options.dedicated = Some(Vec::new());
                    fixture_resident_column(&mut game.world, (0, 0));
                    let mut pickaxe = ItemStack::new("minecraft:diamond_pickaxe", 1);
                    pickaxe.damage = 100;
                    pickaxe.enchant("minecraft:mending", 1);
                    let hub = &mut game.server.lan.as_mut().unwrap().hub;
                    hub.update_guest(12, |g| {
                        g.inventory.fill(None);
                        g.inventory[0] = Some(pickaxe);
                        g.selected = 0;
                    })
                    .unwrap();
                    let xp = |game: &crate::game::ServerGame<'_>, conn: u32| {
                        game.server
                            .lan
                            .as_ref()
                            .unwrap()
                            .hub
                            .guest(conn)
                            .unwrap()
                            .xp_total
                    };
                    let (first_before, second_before) = (xp(game, 12), xp(game, 13));
                    game.add_orb([3.0, 64.0, 5.0], 7);
                    game.entities.orbs[0].core.position = Vec3::new(3.0, 64.0, 5.0);
                    let orb_id = game.entities.orbs[0].core.id;
                    let orb = mod_api::prelude::EntitiesServerHost::experience_orb(
                        game,
                        game.entity(orb_id).unwrap(),
                    )
                    .unwrap()
                    .unwrap();
                    probe.heard.lock().unwrap().clear();
                    probe.left.lock().unwrap().clear();
                    if kill {
                        *probe.kill.lock().unwrap() = Some(orb);
                    } else {
                        *probe.touch.lock().unwrap() = Some((game.player(13).unwrap(), orb));
                    }
                    let gi = game
                        .server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guests
                        .connection_index(12)
                        .unwrap();
                    game.guest_orbs(gi);
                    game.native_removals_flush();
                    let heard: Vec<_> = probe.heard.lock().unwrap().clone();
                    assert_eq!(heard, if kill { Vec::new() } else { vec![Ok(false)] });
                    let left = probe
                        .left
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|&&e| e == orb_id)
                        .count();
                    assert_eq!(left, 1, "kill {kill}: the orb leaves once");
                    assert!(game.entities.orbs.is_empty(), "kill {kill}");
                    assert_eq!((xp(game, 12), xp(game, 13)), (first_before, second_before));
                    let damage = game
                        .server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(12)
                        .unwrap()
                        .inventory[0]
                        .as_ref()
                        .map(|s| s.damage);
                    assert_eq!(damage, Some(86), "kill {kill}");
                });
            }
        });
    }

    /// The host's own orb pass, with and without a `pickup_xp` listener, and the guests' own
    /// pass, against vanilla 26.3 (`tools/test_orb_pickup_parity.py` checks the expected lines
    /// against `VanillaOrbPickupOracle` on the pinned jar): per tick the `takeXpDelay`, the takes
    /// and removals in order, every orb's value and count, the points given and the Mending
    /// items' damage, and at the end the player random's next long. Each case seeds the player's
    /// own random; the orbs all touch, so every pick is `Util.getRandom(orbs, this.random)`.
    #[test]
    #[ignore = "daily"]
    fn the_orb_passes_take_orbs_and_mend_as_vanilla_does() {
        let cases = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/orb_pickup.jsonl"
        ));
        let expected = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/orb_pickup_expected.txt"
        ));
        let expected: Vec<&str> = expected.lines().filter(|l| !l.trim().is_empty()).collect();
        let cases: Vec<serde_json::Value> = cases
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(cases.len(), 9);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for pass in ["host", "host-listened", "guest"] {
            let mods: mod_api::Mods = if pass == "host-listened" {
                vec![mod_api::ModEntry::new(
                    "count-orbs",
                    Box::new(CountOrbs(std::sync::Arc::clone(&calls))),
                )]
            } else {
                Vec::new()
            }
            .into();
            let mut lines = Vec::new();
            mod_platform::testing::with_mods(mods, || {
                crate::game::native_guest_turn_tests::with_guests(|game| {
                    fixture_resident_column(&mut game.world, (0, 0));
                    let (_rx12, rx13, _) = observers(game);
                    for case in &cases {
                        orb_pickup_case(game, pass == "guest", case, &rx13, &mut lines);
                    }
                });
            });
            assert_eq!(lines.len(), expected.len(), "{pass}");
            for (i, (got, want)) in lines.iter().zip(&expected).enumerate() {
                assert_eq!(got, want, "{pass}: line {}", i + 1);
            }
        }
        // The host-listened pass takes 28 orbs (the `take` events of the expected lines), each
        // heard once.
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            28,
            "the listener heard each of the host's pass's takes"
        );
    }

    /// One case of `the_orb_passes_take_orbs_and_mend_as_vanilla_does`, by the host's own pass or
    /// guest 12's, its lines appended to `lines` in the oracle's format.
    fn orb_pickup_case(
        game: &mut crate::game::ServerGame<'_>,
        guest: bool,
        case: &serde_json::Value,
        rx13: &std::sync::mpsc::Receiver<sunrise_sim::lan::Out>,
        lines: &mut Vec<String>,
    ) {
        use sunrise_core::random::{EntityRandom, LegacyRandom, RandomSource};
        while !game.entities.orbs.is_empty() {
            game.remove_orb(0);
        }
        let seed: i64 = case["seed"].as_str().unwrap().parse().unwrap();
        let mending = |item: &str, damage: &serde_json::Value| {
            damage.as_u64().map(|damage| {
                let mut stack = ItemStack::new(item, 1);
                stack.damage = damage as u32;
                stack.enchant("minecraft:mending", 1);
                stack
            })
        };
        let main = mending("minecraft:diamond_pickaxe", &case["main"]);
        let feet = mending("minecraft:diamond_boots", &case["feet"]);
        let delay = case["delay"].as_u64().unwrap() as u32;
        let at = Vec3::new(3.0, 64.0, 5.0);
        // The oracle starts each case with a fresh player: no experience carries over.
        game.experience = Default::default();
        if guest {
            // A turn builds guest 12's body, whose random the case then seeds.
            let _ = game.as_guest(12, |_| ());
            let hub = &mut game.server.lan.as_mut().unwrap().hub;
            hub.update_guest(12, |g| {
                g.position = [at.x, at.y, at.z];
                g.inventory.fill(None);
                g.inventory[0] = main.clone();
                g.selected = 0;
                g.offhand = None;
                g.armor = [None, None, None, feet.clone()];
                g.motion.as_mut().expect("the turn built a body").random =
                    EntityRandom::own(LegacyRandom::new(seed));
                g.xp_level = 0;
                g.xp_progress = 0.0;
                g.xp_total = 0;
            })
            .unwrap();
            let host = game.server.lan.as_mut().unwrap();
            host.play.entry(12).or_default().xp_delay = delay;
        } else {
            game.player = Some(sunrise_sim::motion::PlayerMotion::new(game.motion, at));
            crate::game::native_entity_refs::tests::bind_local_player(game, 20, 123);
            game.player.as_mut().unwrap().random = EntityRandom::own(LegacyRandom::new(seed));
            game.selected = 0;
            game.inventory.fill(None);
            game.inventory[0] = main.clone();
            game.offhand = None;
            game.armor = [None, None, None, feet.clone()];
            game.server.xp_delay = delay;
        }
        let mut ids = Vec::new();
        for orb in case["orbs"].as_array().unwrap() {
            game.add_orb([at.x, at.y, at.z], orb[0].as_u64().unwrap() as u32);
            let added = game.entities.orbs.last_mut().unwrap();
            added.core.position = at;
            added.count = orb[1].as_u64().unwrap() as u32;
            let id = added.core.id;
            ids.push(id);
            track_entity(game, id, "minecraft:experience_orb");
        }
        let _ = received(rx13);
        let gi = game
            .server
            .lan
            .as_ref()
            .unwrap()
            .hub
            .guests
            .connection_index(12)
            .unwrap();
        let state = |game: &crate::game::ServerGame<'_>| {
            if guest {
                let host = game.server.lan.as_ref().unwrap();
                let g = host.hub.guest(12).unwrap();
                let delay = host.play.get(&12).map_or(0, |p| p.xp_delay);
                (
                    delay,
                    g.xp_total,
                    g.inventory[0].clone(),
                    g.armor[3].clone(),
                )
            } else {
                (
                    game.server.xp_delay,
                    game.experience.total,
                    game.inventory[0].clone(),
                    game.armor[3].clone(),
                )
            }
        };
        let damage = |stack: &Option<ItemStack>| {
            stack
                .as_ref()
                .map_or_else(|| "-".to_owned(), |s| s.damage.to_string())
        };
        lines.push(format!("case {}", case["name"].as_str().unwrap()));
        for tick in 1..=case["ticks"].as_u64().unwrap() {
            let present = |game: &crate::game::ServerGame<'_>| -> Vec<bool> {
                ids.iter()
                    .map(|id| game.entities.orbs.iter().any(|o| o.core.id == *id))
                    .collect()
            };
            let before = present(game);
            let (_, points_before, _, _) = state(game);
            if guest {
                game.guest_orbs(gi);
            } else {
                game.tick_experience();
            }
            let (takes, _) = takes_and_sounds(&received(rx13));
            let mut events: Vec<String> = takes
                .iter()
                .map(|(orb, _, amount)| {
                    let index = ids.iter().position(|id| *id as i32 == *orb).unwrap();
                    format!("take {index} {amount}")
                })
                .collect();
            let after = present(game);
            for (i, (was, is)) in before.iter().zip(&after).enumerate() {
                if *was && !*is {
                    events.push(format!("removed {i}"));
                }
            }
            let orbs: String = ids
                .iter()
                .map(
                    |id| match game.entities.orbs.iter().find(|o| o.core.id == *id) {
                        Some(o) => format!(" {}:{}", o.value, o.count),
                        None => " x".to_owned(),
                    },
                )
                .collect();
            let (delay, points, main, feet) = state(game);
            lines.push(format!(
                "tick {tick} delay {delay} events [{}] orbs{orbs} points {} main {} feet {}",
                events.join(", "),
                points - points_before,
                damage(&main),
                damage(&feet)
            ));
        }
        let next = if guest {
            let hub = &mut game.server.lan.as_mut().unwrap().hub;
            hub.update_guest(12, |g| g.motion.as_mut().unwrap().random.next_long())
                .unwrap()
        } else {
            game.player.as_mut().unwrap().random.next_long()
        };
        lines.push(format!("random {next}"));
    }
}
