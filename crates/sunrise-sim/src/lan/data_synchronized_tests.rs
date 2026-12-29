//! The synchronized registries of 26.4 and what a client is sent of them.
use super::*;
use crate::advancements::NoSources;
use sunrise_world::loot::default_generation;

/// `RegistryDataLoader.SYNCHRONIZED_REGISTRIES` read from the 26.4 server jar with javap.
const VANILLA_26_4: &str = "worldgen/biome chat_type trim_pattern trim_material wolf_variant \
    wolf_sound_variant pig_variant pig_sound_variant frog_variant cat_variant cat_sound_variant \
    cow_variant cow_sound_variant chicken_variant chicken_sound_variant zombie_nautilus_variant \
    painting_variant sulfur_cube_archetype dimension_type damage_type banner_pattern enchantment \
    jukebox_song instrument test_environment test_instance dialog world_clock timeline \
    decorated_pot_pattern block_transformer worldgen/block_state_provider block_sound_set \
    dispense_behavior";

#[test]
fn the_synchronized_registries_are_vanillas_in_its_order() {
    let sent: Vec<_> = SYNCHRONIZED
        .iter()
        .map(|key| key.strip_prefix("minecraft:").unwrap())
        .collect();
    assert_eq!(sent, VANILLA_26_4.split_whitespace().collect::<Vec<_>>());
}

/// The prepared sound sets and dispense behaviors go by name to a client with the core pack, with
/// data to one without it, and the sound sets' tag is bound.
#[test]
#[ignore = "daily"]
fn prepared_sound_sets_and_dispense_behaviors_reach_clients() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/sunrise-client")
        .join(sunrise_core::VANILLA_VERSION);
    let sync = SyncData::load(
        &root,
        &sunrise_world::loot::PackOverlay::NONE,
        &sunrise_world::item_defaults::read(&root).unwrap(),
        &crate::crafting::ResolvedSources::default(),
        default_generation(),
        &NoSources,
    )
    .unwrap();
    for known_pack in [true, false] {
        let packets = sync.registry_packets(known_pack, &LevelShapes::VANILLA);
        assert_eq!(
            packets
                .iter()
                .map(|p| p.registry.as_str())
                .collect::<Vec<_>>(),
            SYNCHRONIZED
        );
        // The jar's file counts of the two folders.
        for (registry, count) in [
            ("minecraft:block_sound_set", 138),
            ("minecraft:dispense_behavior", 27),
        ] {
            let packet = packets.iter().find(|p| p.registry == registry).unwrap();
            assert_eq!(packet.entries.len(), count, "{registry}");
            assert!(
                packet
                    .entries
                    .iter()
                    .all(|e| e.data.is_none() == known_pack)
            );
        }
    }
    let tags = sync
        .tags
        .registries
        .iter()
        .find(|r| r.registry == "minecraft:block_sound_set")
        .unwrap();
    assert_eq!(tags.tags[0].name, "minecraft:sounds_wooden");
    assert_eq!(tags.tags[0].ids.len(), 5);
}
