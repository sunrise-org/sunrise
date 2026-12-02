#![cfg(test)]
#[cfg(test)]
pub(crate) mod tests {
    use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1;
    /// Records each entity tick notification.
    struct Displays {
        heard: Heard,
    }

    /// A listener's calls, in order: the phase and the entities told.
    type HeardEntries = Vec<(&'static str, u32)>;
    type Heard = Arc<std::sync::Mutex<HeardEntries>>;
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for Displays {
        fn entity_tick_pre(
            &self,
            _: mod_api::HostSide<'_>,
            event: &mut mod_api::EntityTickPreEvent<'_>,
        ) -> mod_api::Flow {
            self.heard.lock().unwrap().push(("pre", event.entity));
            mod_api::Flow::Continue
        }
        fn entity_tick_post(
            &self,
            _: mod_api::HostSide<'_>,
            event: &mut mod_api::EntityTickPostEvent<'_>,
        ) {
            self.heard.lock().unwrap().push(("post", event.entity));
        }
    }

    use std::sync::Arc;

    use sunrise_core::position::ChunkPos;

    use sunrise_level::chunk::Chunk;

    #[test]
    #[ignore = "daily"]
    fn dispatch_ticks_both_owners_of_each_located_kind() {
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
            game.build_registries();
            game.set_allow_commands(true);
            lp.common.lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            lp.common.lv
                .block_ticks
                .add_empty_chunk(ChunkPos::new(0, 0))
                .unwrap();
            for x in [4, 12] {
                assert!(game.run_command(lp, &format!("summon tnt {x} 70 4 {{fuse:80}}")));
                assert!(game.run_command(lp, &format!(
                    "summon falling_block {x} 70 8 {{BlockState:{{Name:\"minecraft:sand\"}},Time:1}}"
                )));
                assert!(game.run_command(lp, &format!("summon experience_orb {x} 70 12 {{Value:1}}")));
            }
            // Existing residents whose spawn packets were already announced.
            game.server.ordered.announced = sunrise_sim::join_seq::JoinSeq::MAX;
            lp.lv.chunk_ticking.tickets.update(None);
            game.begin_ordered_ticks(lp);
            game.run_ordered_ticks(lp, sunrise_sim::join_seq::JoinSeq::MAX, false)
                .unwrap();
            assert_eq!(
                lp.common.lv
                    .entities
                    .tnts
                    .iter()
                    .map(|t| t.fuse)
                    .collect::<Vec<_>>(),
                [79, 79]
            );
            assert_eq!(
                lp.common.lv
                    .entities
                    .falling
                    .iter()
                    .map(|f| f.age)
                    .collect::<Vec<_>>(),
                [2, 2]
            );
            assert_eq!(
                lp.common.lv
                    .entities
                    .orbs
                    .iter()
                    .map(|o| o.age)
                    .collect::<Vec<_>>(),
                [1, 1]
            );
        });
        });
    }
    /// Two text displays, which the server keeps without simulating them, through a level's
    /// entity phase: their ids and what the listener heard.
    fn display_ticks() -> (Vec<u32>, HeardEntries) {
        let heard = Heard::default();
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "display-ticks",
            Box::new(Displays {
                heard: heard.clone(),
            }),
        )]
        .into();
        let mut ids = Vec::new();
        mod_platform::testing::with_mods(mods, || {
            super::super::native_entity_refs::tests::with_game(|game| {
                game.with_turn(|game, lp| {
                    game.build_registries();
                    game.set_allow_commands(true);
                    lp.common
                        .lv
                        .world
                        .chunks
                        .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
                    lp.common
                        .lv
                        .block_ticks
                        .add_empty_chunk(ChunkPos::new(0, 0))
                        .unwrap();
                    for x in [4, 12] {
                        assert!(game.run_command(
                            lp,
                            &format!("summon text_display {x} 70 4 {{text:\"x\"}}")
                        ));
                    }
                    ids = lp.lv.others.0.iter().map(|o| o.id).collect();
                    lp.lv.chunk_ticking.tickets.update(None);
                    game.begin_ordered_ticks(lp);
                    game.run_ordered_ticks(lp, sunrise_sim::join_seq::JoinSeq::MAX, false)
                        .unwrap();
                });
            });
        });
        let heard = std::mem::take(&mut *heard.lock().unwrap());
        (ids, heard)
    }
    #[test]
    #[ignore = "daily"]
    fn displays_are_bracketed_one_by_one_in_join_order() {
        let (ids, heard) = display_ticks();
        assert_eq!(ids.len(), 2);
        assert_eq!(
            heard,
            [
                ("pre", ids[0]),
                ("post", ids[0]),
                ("pre", ids[1]),
                ("post", ids[1]),
            ]
        );
    }
}
