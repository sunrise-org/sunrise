//! `Frog.DATA_VARIANT_ID` (entry 18) carries the synchronized `frog_variant`
//! registry's network id: what the host sends is what the client stores.
use mod_api::EntityId;
use sunrise_client_gameplay::game::remote_mob_data_test_support::{
    apply_registry_data, fixture_mob,
};
use sunrise_core::geometry::Vec3;
use sunrise_gameplay::game::native_entity_refs::tests::with_resident_game;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_sim::lan::data::RegistryRef;
use sunrise_sim::lan::track::pack_entity_dirty;
use sunrise_sim::mobs::Mob;
use sunrise_sim::store::base::{DEFAULT_MAX_AIR, EntityBase};
use sunrise_sim::store::cold::ColdBase;

#[test]
#[ignore = "daily"]
fn a_pack_frog_variant_reaches_the_client_by_network_id() {
    let sent = vec![(18, serializer::FROG_VARIANT, Value::Id(1))];
    let mut client = fixture_mob("minecraft:frog");
    apply_registry_data(&mut client, &sent, 0);
    assert_eq!(client.extra.frog_variant, Some(RegistryRef::new(1)));

    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            let kind = game.res.mob_types().get("minecraft:frog").unwrap().clone();
            let mob = Mob::new(kind, 0.0);
            let base = EntityBase::new(
                EntityId::new(101).unwrap(),
                mob.kind.type_key,
                [0, 0, 0, 101],
                Vec3::new(1.5, 70.0, 1.5),
                DEFAULT_MAX_AIR,
            );
            let key = game.admit_new_mob(lp, base, ColdBase::new(), mob);
            // The default variant is not sent: the client keeps its own default.
            let mut out = Vec::new();
            pack_entity_dirty(&lp.common.lv.store, key, &mut out);
            assert!(out.iter().all(|entry| entry.index != 18));
        });
    });
}
