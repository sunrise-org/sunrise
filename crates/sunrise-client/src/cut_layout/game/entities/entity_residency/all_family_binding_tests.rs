use super::super::native_entity_refs::tests::with_game;
use mod_api::DimensionKey;
use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex},
};
use sunrise_gameplay::game::server_side::entity_residency::SlotAccess;
use sunrise_gameplay_common::game::test_fixtures::fixture_resident_column;
use sunrise_items::items::ItemStack;
use sunrise_mod_runtime::attachments::{
    AttachmentType, Attachments, Holder, index::AttachmentIndex,
};
use sunrise_sim::join_seq::residency::{Kind, table::EntityLookup};

static VALUE: AttachmentType<i32> = AttachmentType {
    namespace: "test",
    name: "all_resident_families",
    default: || 0,
    codec: None,
    copy_on_death: false,
    sync_codec: None,
};

#[test]
#[ignore = "daily"]
fn every_ordinary_resident_family_binds_its_actual_owned_slot() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            // A handle resolves only for an entity in an accessible section
            // (`LevelEntityGetter`); every entity here stands in chunk (0, 0).
            fixture_resident_column(&mut lp.common.lv.world, (0, 0));
            let index = Arc::new(Mutex::new(AttachmentIndex::default()));
            let key = ("test".into(), "all_resident_families".into());
            let mut maps = Vec::new();
            let mut bind = |game: &mut sunrise_gameplay::game::ServerGame<'_>,
                            lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
                            id: u32,
                            expected: Kind| {
                let EntityLookup::Found { location, .. } = game.server_resident_entity(lp, id)
                else {
                    panic!("{expected:?} did not become resident");
                };
                assert_eq!(location.owner.kind, expected);
                let holder = game.entity(lp, id).unwrap();
                let mut map = Attachments::default();
                VALUE.set(&mut map, Holder::Entity(id), 31).unwrap();
                assert_eq!(
                    game.with_resident_slot(
                        lp,
                        &DimensionKey::OVERWORLD,
                        NonZeroU32::new(id).unwrap(),
                        |slot| {
                            assert!(!slot.is_bound(), "{expected:?} was already bound");
                            slot.bind(&mut map, &index, holder);
                            slot.is_bound()
                        }
                    ),
                    SlotAccess::Done(true)
                );
                maps.push(map);
                assert_eq!(
                    index.lock().unwrap().snapshot(&key).len(),
                    maps.len(),
                    "{expected:?} failed to publish"
                );
            };
            macro_rules! summon {
            ($name:literal, $kind:ident, $path:expr $(; $core:ident)?) => {{
                game.summon_with_nbt(lp, concat!("minecraft:", $name), [0.5, 70.0, 0.5], "{}").unwrap();
                game.lan_assign_ids(lp);
                let id = $path[0].$($core .)?id;
                bind(game, lp, id, Kind::$kind);
            }};
        }
            summon!("pig", Mob, lp.common.lv.entities.mobs; core);
            game.summon_with_nbt(
                lp,
                "minecraft:item",
                [0.5, 70.0, 0.5],
                "{Item:{id:\"minecraft:stone\",count:1}}",
            )
            .unwrap();
            game.lan_assign_ids(lp);
            let id = lp.common.lv.entities.dropped[0].core.id;
            bind(game, lp, id, Kind::Item);
            summon!("experience_orb", Orb, lp.common.lv.entities.orbs; core);
            summon!("snowball", Projectile, lp.common.lv.entities.projectiles; core);
            summon!("armor_stand", Stand, lp.common.lv.entities.armor_stands; core);
            summon!("item_frame", Frame, lp.common.lv.entities.item_frames);
            summon!("painting", Painting, lp.common.lv.entities.paintings);
            summon!("oak_boat", Boat, lp.common.lv.entities.boats; core);
            summon!("minecart", Cart, lp.common.lv.entities.carts; core);
            summon!("marker", Other, lp.lv.others.0);
            game.add_fangs(lp, [0.5, 70.0, 0.5], 0.0, 0, 0);
            let id = lp.common.lv.entities.fangs.list[0].id;
            bind(game, lp, id, Kind::Fangs);
            summon!("end_crystal", Crystal, lp.common.lv.entities.crystals);
            summon!("tnt", Tnt, lp.common.lv.entities.tnts; core);
            summon!("falling_block", Falling, lp.common.lv.entities.falling; core);
            summon!("firework_rocket", Rocket, lp.common.lv.entities.rockets; core);
            game.summon_with_nbt(lp, "minecraft:trident", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            let id = lp.common.lv.entities.tridents[0].core.id;
            bind(game, lp, id, Kind::Trident);
            game.add_ominous_item_spawner(
                lp,
                ItemStack::new("minecraft:stone", 1),
                [0.5, 70.0, 0.5],
                60,
            );
            let id = lp.common.lv.entities.ominous_spawners[0].id;
            bind(game, lp, id, Kind::Spawner);
            summon!("area_effect_cloud", Cloud, lp.common.lv.entities.breath_clouds);
            summon!("lightning_bolt", Bolt, lp.common.lv.entities.bolts);
            summon!("cushion", Cushion, lp.common.lv.entities.cushions);
            let fence = [0, 70, 0];
            game.tie_knot(lp, fence);
            let mob_id = lp.common.lv.entities.mobs[0].core.id;
            assert!(game.set_leash(
                lp,
                sunrise_gameplay_common::game::commands_common::Target::Mob(mob_id),
                sunrise_sim::mobs::leash::Holder::Knot(fence),
                None,
            ));
            let id = lp.common.lv.entities.knots[0].id;
            bind(game, lp, id, Kind::Knot);
            game.summon_with_nbt(lp, "minecraft:ender_dragon", [0.5, 70.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            let id = lp.common.lv.entities.dragon.as_ref().unwrap().id;
            bind(game, lp, id, Kind::Dragon);
            // #792: a general row joins its own family's list; the lookup is the
            // same table path every family takes.
            lp.common.lv.entities.general.rows.push(
                sunrise_gameplay_common::game::general::GeneralRow {
                    core: sunrise_sim::entity_core::EntityCore::new(
                        mod_api::__private::entity_types::MARKER,
                        4242,
                        sunrise_core::geometry::Vec3::ZERO,
                        sunrise_core::geometry::Vec3::ZERO,
                    ),
                    uuid: [11, 12, 13, 14],
                    type_slot: 0,
                    previous: sunrise_core::geometry::Vec3::ZERO,
                    rotation: [0.0, 0.0],
                    previous_rotation: [0.0, 0.0],
                    owner: None,
                    fall_distance: 0.0,
                    custom_name: None,
                    custom_name_visible: false,
                    base: Default::default(),
                    on_ground: false,
                    tick_count: 0,
                    no_physics: false,
                    horizontal_collision: false,
                    vertical_collision: false,
                    vertical_collision_below: false,
                    fluids: Default::default(),
                    under_water: false,
                    payload_version: 1,
                    payload_bytes: Vec::new(),
                    mount: None,
                    vehicle_order: 0,
                    boarding_cooldown: 0,
                    attachment_lifetime: Default::default(),
                },
            );
            bind(game, lp, 4242, Kind::General);
            assert_eq!(maps.len(), 23);
            assert_eq!(index.lock().unwrap().snapshot(&key).len(), 23);
        });
    });
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
