#![cfg(feature = "client")]
use crate::game::server_side::native_entity_refs::tests::with_client_game;
use {
    sunrise_items::items::ItemStack, sunrise_sim::first_person_sim::Hand, sunrise_sim::mobs::Mob,
};

#[test]
#[ignore = "daily"]
fn remote_mob_takes_only_adult_piglin_currency_with_free_offhand() {
    mod_platform::testing::with_mods(Vec::new().into(), || {
        with_client_game(|g| {
            g.with_here(|g, lp| {
                let (pipe, _server) = sunrise_protocol::connection::Pipe::pair();
                g.connect_local(lp, pipe, "PiglinUseTest").unwrap();
                lp.common
                    .pl
                    .player
                    .set_live(sunrise_sim::motion::PlayerMotion::new(
                        g.motion,
                        sunrise_core::geometry::Vec3::new(4.5, 100.0, 4.5),
                    ));
                let kind = g.res.mob_types().get("minecraft:piglin").unwrap().clone();
                let at = sunrise_core::geometry::Vec3::new(0.0, 100.0, 0.0);
                let mob = Mob::new(kind, 0.0);
                let bounds = mob.bounds_at(at);
                let key = g.admit_object_replica(lp, 7, mob.kind.type_key, at, [0.0, 0.0], bounds);
                lp.common.lv.bodies.mobs.insert(key, mob);
                lp.common
                    .lv
                    .bodies
                    .mobs
                    .get_mut(key)
                    .unwrap()
                    .extra
                    .set_slot_stack(sunrise_items::equipment::OFFHAND, None);
                lp.common.lv.bodies.mobs.get_mut(key).unwrap().extra.age = 0;
                lp.common.pl.inventory[lp.common.pl.selected] =
                    Some(ItemStack::new("minecraft:gold_ingot", 1));
                assert!(g.remote_mob_takes(lp, key, Hand::Main));
                lp.common.lv.bodies.mobs.get_mut(key).unwrap().extra.age = -24000;
                assert!(!g.remote_mob_takes(lp, key, Hand::Main));
                lp.common.lv.bodies.mobs.get_mut(key).unwrap().extra.age = 0;
                lp.common.pl.inventory[lp.common.pl.selected] =
                    Some(ItemStack::new("minecraft:golden_apple", 1));
                assert!(!g.remote_mob_takes(lp, key, Hand::Main));
                g.remote_use_item(lp, Hand::Main);
                assert!(lp.common.pl.using.is_some());
                lp.common.pl.inventory[lp.common.pl.selected] =
                    Some(ItemStack::new("minecraft:gold_ingot", 1));
                lp.common
                    .lv
                    .bodies
                    .mobs
                    .get_mut(key)
                    .unwrap()
                    .extra
                    .set_slot_stack(
                        sunrise_items::equipment::OFFHAND,
                        Some(ItemStack::new("minecraft:gold_ingot", 1)),
                    );
                assert!(!g.remote_mob_takes(lp, key, Hand::Main));
            });
        })
    });
}
