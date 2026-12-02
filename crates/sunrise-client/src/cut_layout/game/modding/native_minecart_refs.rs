#![cfg(test)]
use mod_api::EntityRef;
use mod_api::MinecartKind;
use mod_api::MinecartRef;
use sunrise_gameplay_common::game::minecarts::CartKind;
use sunrise_gameplay_common::game::minecarts::Minecart;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

#[cfg(test)]
mod tests {
    use super::super::native_entity_refs::tests::with_resident_game;
    use super::*;
    use mod_api::WorldEpoch;
    use sunrise_core::geometry::Vec3;
    use sunrise_core::nbt::Tag;
    use sunrise_gameplay_common::game::api_values::TryIntoApi;
    use sunrise_sim::entities::ArmorStand;

    fn spawn(
        game: &mut sunrise_gameplay::game::ServerGame<'_>,
        lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
        id: u32,
        kind: CartKind,
    ) -> MinecartRef {
        lp.common
            .lv
            .entities
            .carts
            .push(Minecart::new(id, kind, Vec3::ZERO));
        game.minecart(lp, game.entity(lp, id).unwrap()).unwrap()
    }

    #[test]
    fn furnace_fuel_adds_with_java_int_arithmetic() {
        assert_eq!(
            sunrise_gameplay_common::game::minecarts::furnace_fuel_after(0),
            Some(3600)
        );
        assert_eq!(
            sunrise_gameplay_common::game::minecarts::furnace_fuel_after(28_400),
            Some(32_000)
        );
        assert_eq!(
            sunrise_gameplay_common::game::minecarts::furnace_fuel_after(28_401),
            None
        );
        assert_eq!(
            sunrise_gameplay_common::game::minecarts::furnace_fuel_after(i32::MAX),
            Some(i32::MIN + 3599)
        );
    }

    #[test]
    #[ignore = "daily"]
    fn a_furnace_carts_push_is_read_and_set_through_its_handle() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                let furnace = spawn(game, lp, 50, CartKind::Furnace);
                let chest = spawn(game, lp, 51, CartKind::Chest);
                assert_eq!(game.minecart_push(lp, furnace), Some([0.0, 0.0, 0.0]));
                assert!(game.minecart_set_push(lp, furnace, [0.5, 0.0, -0.5]));
                assert_eq!(game.minecart_push(lp, furnace), Some([0.5, 0.0, -0.5]));
                assert_eq!(
                    lp.common.lv.entities.carts[0].push,
                    Vec3::new(0.5, 0.0, -0.5)
                );
                // Not a furnace cart, or a push that isn't finite: refused.
                assert_eq!(game.minecart_push(lp, chest), None);
                assert!(!game.minecart_set_push(lp, chest, [0.5, 0.0, 0.0]));
                assert!(!game.minecart_set_push(lp, furnace, [f64::NAN, 0.0, 0.0]));
                assert_eq!(game.minecart_push(lp, furnace), Some([0.5, 0.0, -0.5]));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_carts_display_block_and_offset_round_trip_through_its_handle() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                let cart = spawn(game, lp, 60, CartKind::Chest);
                assert_eq!(
                    cart.custom_display_block(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(None)
                );
                assert_eq!(
                    cart.display_offset(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(8)
                );
                let lit = game
                    .block_state_id("minecraft:furnace[facing=east,lit=true]")
                    .unwrap()
                    .try_into_api()
                    .unwrap();
                assert!(cart.set_custom_display_block(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(lit)
                ));
                assert!(cart.set_display_offset(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    3
                ));
                assert_eq!(
                    cart.custom_display_block(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(Some(lit))
                );
                assert_eq!(
                    cart.display_offset(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(3)
                );

                // Saved and loaded back as the same state and offset.
                let saved = lp.common.lv.entities.carts[0].to_nbt([0; 4], None, game.res.items());
                let mut loaded = Minecart::from_nbt(&saved, 61, CartKind::Chest).unwrap();
                sunrise_gameplay_common::game::minecarts::forget_unreadable_display(
                    &mut loaded,
                    |t| game.state_from_nbt(t).is_some(),
                );
                lp.common.lv.entities.carts.push(loaded);
                let loaded = game.minecart(lp, game.entity(lp, 61).unwrap()).unwrap();
                assert_eq!(
                    loaded.custom_display_block(
                        &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp }
                    ),
                    Some(Some(lit))
                );
                assert_eq!(
                    loaded.display_offset(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(3)
                );

                // A state the registry doesn't know is refused; None clears.
                let invalid = mod_api::__private::block_state_from_ordinal(lit.block(), u16::MAX);
                assert!(!cart.set_custom_display_block(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(invalid)
                ));
                assert_eq!(
                    cart.custom_display_block(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(Some(lit))
                );
                assert!(cart.set_custom_display_block(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    None
                ));
                assert_eq!(
                    cart.custom_display_block(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(None)
                );
                assert!(
                    lp.common.lv.entities.carts[0]
                        .to_nbt([0; 4], None, game.res.items())
                        .get("DisplayState")
                        .is_none()
                );
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn minecart_handles_narrow_read_and_write_by_kind() {
        if super::super::native_entity_refs::tests::run_fresh_cases(
            "cut_layout::game::server_side::native_minecart_refs::tests::minecart_handles_narrow_read_and_write_by_kind",
            "SUNRISE_MINECART_HANDLES_CASE",
            &["handles"],
        ) {
            return;
        }
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                let kinds = [
                    (CartKind::Rideable, MinecartKind::Rideable),
                    (CartKind::Chest, MinecartKind::Chest),
                    (CartKind::Furnace, MinecartKind::Furnace),
                    (CartKind::Tnt, MinecartKind::Tnt),
                    (CartKind::Hopper, MinecartKind::Hopper),
                    (CartKind::CommandBlock, MinecartKind::CommandBlock),
                    (CartKind::Spawner, MinecartKind::Spawner),
                ];
                let carts: Vec<_> = kinds
                    .iter()
                    .zip(10..)
                    .map(|((kind, _), id)| spawn(game, lp, id, *kind))
                    .collect();
                for (cart, (_, expected)) in carts.iter().zip(kinds) {
                    assert_eq!(
                        cart.kind(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some(expected)
                    );
                }
                let [rideable, _, furnace, tnt, hopper, ..] = carts[..] else {
                    unreachable!()
                };
                lp.common
                    .lv
                    .entities
                    .armor_stands
                    .push(ArmorStand::new(99, Vec3::ZERO, 0.0));
                assert!(game.minecart(lp, game.entity(lp, 99).unwrap()).is_none());

                // Max speed: old behaviour, water, furnace, then the experiment's rule.
                assert_eq!(
                    rideable.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(0.4)
                );
                assert_eq!(
                    furnace.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(0.2)
                );
                lp.common.lv.entities.carts.update(2, |c| c.in_water = true);
                assert_eq!(
                    furnace.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(0.2 * 0.75)
                );
                lp.common
                    .lv
                    .entities
                    .carts
                    .update(2, |c| c.in_water = false);
                let mut features = game.level.enabled_features.to_vec();
                features.push("minecraft:minecart_improvements".into());
                game.level.enabled_features = features.into();
                game.ui.rules = sunrise_game_data::gamerules::GameRules::with_features(
                    &game.level.enabled_features,
                );
                assert_eq!(
                    rideable.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(8.0 / 20.0)
                );
                assert_eq!(
                    furnace.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(8.0 / 20.0 * 0.5)
                );
                lp.common.lv.entities.carts.update(0, |c| c.in_water = true);
                assert_eq!(
                    rideable.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(8.0 / 20.0 * 0.5)
                );

                assert_eq!(
                    rideable.is_on_rails(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(false)
                );
                lp.common.lv.entities.carts.update(0, |c| c.on_rails = true);
                assert_eq!(
                    rideable.is_on_rails(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );

                assert!(rideable.set_flipped(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    true
                ));
                assert_eq!(
                    rideable.flipped(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );
                assert!(rideable.set_damage(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    12.5
                ));
                assert!(rideable.set_hurt_time(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    7
                ));
                assert_eq!(
                    (
                        rideable.damage(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        rideable.hurt_time(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        })
                    ),
                    (Some(12.5), Some(7))
                );
                let saved = lp.common.lv.entities.carts[0].to_nbt([0; 4], None, game.res.items());
                assert_eq!(saved.get("FlippedRotation"), Some(&Tag::Byte(1)));

                // Furnace fuel, saved and synced as the lit flag.
                assert_eq!(
                    furnace.fuel(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(0)
                );
                assert!(furnace.set_fuel(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    3600
                ));
                assert_eq!(
                    furnace.fuel(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(3600)
                );
                assert!(!tnt.set_fuel(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    5
                ));
                assert_eq!(
                    tnt.fuel(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                let saved = lp.common.lv.entities.carts[2].to_nbt([0; 4], None, game.res.items());
                assert_eq!(saved.get("Fuel"), Some(&Tag::Short(3600)));
                // The field is an int; only the save casts to a short.
                assert!(furnace.set_fuel(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    40_000
                ));
                assert_eq!(
                    furnace.fuel(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(40_000)
                );
                assert_eq!(
                    lp.common.lv.entities.carts[2]
                        .to_nbt([0; 4], None, game.res.items())
                        .get("Fuel"),
                    Some(&Tag::Short(40_000_i32 as i16))
                );
                assert!(furnace.set_fuel(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    i32::MIN
                ));
                assert_eq!(
                    furnace.fuel(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(i32::MIN)
                );
                assert!(furnace.set_fuel(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    3600
                ));

                // TNT fuse.
                assert_eq!(
                    tnt.fuse(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(-1)
                );
                game.start_audio_capture();
                assert!(
                    tnt.prime_fuse(&mut sunrise_gameplay::game::server_side::ServerAt {
                        g: game,
                        lp
                    })
                );
                assert_eq!(
                    tnt.fuse(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(80)
                );
                // MinecartTNT.primeFuse broadcasts entity event 70 for clients.
                assert!(
                    lp.lv
                        .lan_queues
                        .entity_events
                        .iter()
                        .any(|e| (e.0, e.1) == (tnt.entity().id() as i32, 70))
                );
                game.stop_audio_capture();
                assert_eq!(
                    lp.common.lv.entities.carts[3]
                        .to_nbt([0; 4], None, game.res.items())
                        .get("fuse"),
                    Some(&Tag::Int(80))
                );
                assert!(
                    !furnace.prime_fuse(&mut sunrise_gameplay::game::server_side::ServerAt {
                        g: game,
                        lp
                    })
                );
                game.ui.rules.set(
                    "tnt_explodes",
                    sunrise_game_data::gamerules::Value::Bool(false),
                );
                lp.common.lv.entities.carts.update(3, |c| c.fuse = -1);
                assert!(
                    !tnt.prime_fuse(&mut sunrise_gameplay::game::server_side::ServerAt {
                        g: game,
                        lp
                    })
                );
                assert_eq!(
                    tnt.fuse(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(-1)
                );

                // The tick counts wobble down only while positive.
                assert!(rideable.set_hurt_time(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    i32::MIN
                ));
                assert!(rideable.set_damage(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    0.0
                ));
                game.tick_carts(lp);
                assert_eq!(
                    rideable.hurt_time(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(i32::MIN)
                );
                assert!(rideable.set_hurt_time(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    -1
                ));
                assert!(rideable.set_damage(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    -0.5
                ));
                game.tick_carts(lp);
                assert_eq!(
                    (
                        rideable.hurt_time(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        rideable.damage(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        })
                    ),
                    (Some(-1), Some(-0.5))
                );
                assert!(rideable.set_hurt_time(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    3
                ));
                assert!(rideable.set_damage(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    2.5
                ));
                game.tick_carts(lp);
                assert_eq!(
                    (
                        rideable.hurt_time(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        rideable.damage(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        })
                    ),
                    (Some(2), Some(1.5))
                );

                // Hopper.
                assert_eq!(
                    hopper.hopper_enabled(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );
                assert!(hopper.set_hopper_enabled(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    false
                ));
                assert_eq!(
                    lp.common.lv.entities.carts[4]
                        .to_nbt([0; 4], None, game.res.items())
                        .get("Enabled"),
                    Some(&Tag::Byte(0))
                );
                assert!(!rideable.set_hopper_enabled(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    false
                ));
                assert_eq!(
                    rideable.hopper_enabled(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                // Command block: the write resets the success count and syncs the command and output
                // for clients (`onUpdated`), and the cart then runs the new command.
                let command = carts[5];
                assert_eq!(
                    command
                        .command(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        })
                        .as_deref(),
                    Some("")
                );
                lp.common
                    .lv
                    .entities
                    .carts
                    .update(5, |c| c.command.success_count = 3);
                assert!(command.set_command(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    "gamerule mob_griefing false"
                ));
                assert_eq!(
                    command
                        .command(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        })
                        .as_deref(),
                    Some("gamerule mob_griefing false")
                );
                let cart = &lp.common.lv.entities.carts[5];
                assert_eq!(cart.command.success_count, 0);
                assert_eq!(cart.synced_command, "gamerule mob_griefing false");
                assert!(cart.synced_output.is_none());
                let id = command.entity().id();
                assert!(
                    game.ui
                        .rules
                        .bool_at(sunrise_game_data::gamerules::vanilla::MOB_GRIEFING)
                );
                assert!(game.perform_cart_command(lp, id));
                assert!(
                    !game
                        .ui
                        .rules
                        .bool_at(sunrise_game_data::gamerules::vanilla::MOB_GRIEFING),
                    "the new command ran"
                );
                assert!(!rideable.set_command(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    "say hi"
                ));
                assert_eq!(
                    rideable.command(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                let stale = MinecartRef::new(EntityRef::new(
                    WorldEpoch::new(rideable.entity().epoch().get() + 1),
                    rideable.entity().id(),
                ));
                assert_eq!(
                    stale.kind(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert!(!stale.set_flipped(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    false
                ));
                assert_eq!(
                    stale.max_speed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
            });
        });
    }
}
