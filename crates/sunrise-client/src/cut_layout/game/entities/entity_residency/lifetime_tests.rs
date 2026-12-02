use mod_api::DimensionKey;
use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex},
};
use sunrise_items::items::ItemStack;
use sunrise_mod_runtime::attachments::{
    AttachmentType, Attachments, HasAttachmentLifetime, Holder, index::AttachmentIndex,
};
use sunrise_sim::join_seq::RestoreOrder;
use {
    sunrise_gameplay::game::entity_residency::SlotAccess,
    sunrise_gameplay::game::native_entity_refs::tests::with_game,
};

static VALUE: AttachmentType<i32> = AttachmentType {
    namespace: "test",
    name: "resident_family_lifetime",
    default: || 0,
    codec: None,
    copy_on_death: false,
    sync_codec: None,
};

// All cases use one resource graph. Keep both the external map and the old
// published batch alive when dropping the actual owner: neither may retain
// registration authority. Moving the actual owner out and back must retain it.
macro_rules! check_list {
    (core: $game:ident, $lp:ident, $($field:tt).+) => {
        check_list!(@id $lp.common.$($field).+[0].core.id, $game, $lp, common, $($field).+)
    };
    (server: $game:ident, $lp:ident, $($field:tt).+) => {
        check_list!(@id $lp.lv.$($field).+[0].id, $game, $lp, lv, $($field).+)
    };
    ($game:ident, $lp:ident, $($field:tt).+) => {
        check_list!(@id $lp.common.$($field).+[0].id, $game, $lp, common, $($field).+)
    };
    (@id $owner_id:expr, $game:ident, $lp:ident, $base:ident, $($field:tt).+) => {{
        let id = $owner_id;
        let holder = $game.entity($lp, id).expect(stringify!($($field).+));
        let id = NonZeroU32::new(id).unwrap();
        let index = Arc::new(Mutex::new(AttachmentIndex::default()));
        let key = ("test".into(), "resident_family_lifetime".into());
        let mut values = Attachments::default();
        VALUE.set(&mut values, Holder::Entity(id.get()), 31).unwrap();
        let result = $game.with_resident_slot($lp, &DimensionKey::OVERWORLD, id, |slot| {
            slot.bind(&mut values, &index, holder);
            slot.registration().unwrap()
        });
        let SlotAccess::Done(registration) = result else { panic!("{} unavailable", stringify!($($field).+)) };
        $lp.$base.$($field).+.update(0, |owner| assert!(registration.same_registration(&owner.attachment_lifetime().registration().unwrap())));
        let before = index.lock().unwrap().snapshot(&key);
        assert_eq!(before.len(), 1, "{} did not publish", stringify!($($field).+));
        let lifted = $lp.$base.$($field).+.lift();
        assert_eq!($game.with_resident_slot($lp, &DimensionKey::OVERWORLD, id, |_| ()), SlotAccess::Taken);
        assert_eq!(index.lock().unwrap().snapshot(&key).len(), 1);
        $lp.$base.$($field).+.restore(lifted, RestoreOrder::SurvivorsFirst);
        assert_eq!($game.with_resident_slot($lp, &DimensionKey::OVERWORLD, id, |slot| registration.same_registration(&slot.registration().unwrap())), SlotAccess::Done(true));
        $lp.$base.$($field).+.clear();
        assert!(index.lock().unwrap().snapshot(&key).is_empty(), "{} registration survived actual owner drop", stringify!($($field).+));
        assert_eq!(before.len(), 1);
        assert_eq!($game.with_resident_slot($lp, &DimensionKey::OVERWORLD, id, |_| ()), SlotAccess::Missing);
        VALUE.set(&mut values, Holder::Entity(id.get()), 32).unwrap();
        assert!(index.lock().unwrap().snapshot(&key).is_empty());
    }};
}

#[test]
#[ignore = "daily"]
fn resident_new_family_lifetimes_bind_move_and_retire() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            sunrise_gameplay::game::native_entity_refs::tests::prepare_entity_ticking_neighborhood(
                game,
                lp,
                sunrise_core::position::ChunkPos::new(0, 0),
            );
            game.summon_with_nbt(lp, "minecraft:marker", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            check_list!(server: game, lp, others.0);

            game.add_fangs(lp, [0.5, 70.0, 0.5], 0.0, 0, 0);
            check_list!(game, lp, lv.entities.fangs.list);

            game.summon_with_nbt(lp, "minecraft:end_crystal", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            check_list!(game, lp, lv.entities.crystals);

            game.summon_with_nbt(lp, "minecraft:tnt", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            check_list!(core: game, lp, lv.entities.tnts);

            game.server.next_entity += 1;
            let id = game.server.next_entity;
            lp.common
                .lv
                .entities
                .knots
                .push(sunrise_gameplay_common::leash_knot::Knot {
                    attachment_lifetime: Default::default(),
                    id,
                    join: Default::default(),
                    fence: [0, 70, 0],
                    fire_ticks: 0,
                    invulnerable: false,
                    no_gravity: false,
                    silent: false,
                    glowing: false,
                });
            check_list!(game, lp, lv.entities.knots);

            game.summon_with_nbt(
                lp,
                "minecraft:firework_rocket",
                [0.5, 70.0, 0.5],
                "{LifeTime:20}",
            )
            .unwrap();
            game.lan_assign_ids(lp);
            check_list!(core: game, lp, lv.entities.rockets);

            game.summon_with_nbt(lp, "minecraft:trident", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            check_list!(core: game, lp, lv.entities.tridents);

            game.add_ominous_item_spawner(
                lp,
                ItemStack::new("minecraft:stone", 1),
                [0.5, 70.0, 0.5],
                60,
            );
            check_list!(game, lp, lv.entities.ominous_spawners);

            game.summon_with_nbt(lp, "minecraft:area_effect_cloud", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            check_list!(game, lp, lv.entities.breath_clouds);

            game.summon_with_nbt(lp, "minecraft:ender_dragon", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            let id = NonZeroU32::new(lp.common.lv.entities.dragon.as_ref().unwrap().id).unwrap();
            let holder = game.entity(lp, id.get()).unwrap();
            let index = Arc::new(Mutex::new(AttachmentIndex::default()));
            let key = ("test".into(), "resident_family_lifetime".into());
            let mut values = Attachments::default();
            VALUE
                .set(&mut values, Holder::Entity(id.get()), 41)
                .unwrap();
            let SlotAccess::Done(registration) =
                game.with_resident_slot(lp, &DimensionKey::OVERWORLD, id, |slot| {
                    slot.bind(&mut values, &index, holder);
                    slot.registration().unwrap()
                })
            else {
                panic!("whole dragon has no actual slot")
            };
            assert!(
                registration.same_registration(
                    &lp.common
                        .lv
                        .entities
                        .dragon
                        .as_mut()
                        .unwrap()
                        .attachment_lifetime()
                        .registration()
                        .unwrap()
                )
            );
            let before = index.lock().unwrap().snapshot(&key);
            assert_eq!(before.len(), 1);
            let dragon = lp.common.lv.entities.dragon.extract().unwrap();
            assert_eq!(
                game.with_resident_slot(lp, &DimensionKey::OVERWORLD, id, |_| ()),
                SlotAccess::Taken
            );
            assert_eq!(index.lock().unwrap().snapshot(&key).len(), 1);
            lp.common.lv.entities.dragon.put_back(dragon);
            assert_eq!(
                game.with_resident_slot(lp, &DimensionKey::OVERWORLD, id, |slot| registration
                    .same_registration(&slot.registration().unwrap())),
                SlotAccess::Done(true)
            );
            lp.common.lv.entities.dragon.discard();
            assert!(index.lock().unwrap().snapshot(&key).is_empty());
            assert_eq!(before.len(), 1);
            assert_eq!(
                game.with_resident_slot(lp, &DimensionKey::OVERWORLD, id, |_| ()),
                SlotAccess::Missing
            );
            VALUE
                .set(&mut values, Holder::Entity(id.get()), 42)
                .unwrap();
            assert!(index.lock().unwrap().snapshot(&key).is_empty());
        });
    });
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
