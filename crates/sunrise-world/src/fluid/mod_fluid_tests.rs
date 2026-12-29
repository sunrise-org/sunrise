//! Fluid registry, state codec and mod fluid tests.
use super::*;

fn oil(id: &str, flowing_id: &str) -> ModFluid {
    register_mod_fluid(ModFluidType {
        id: id.into(),
        flowing_id: flowing_id.into(),
        block_id: id.into(),
        bucket: Some(format!("{id}_bucket")),
        rules: ModFluidRules {
            tick_delay: 20,
            drop_off: 2,
            slope_find_distance: 2,
            converts_to_source: false,
        },
    })
    .unwrap()
}
/// #6039: a mod fluid whose liquid block has its own id is found by that block's name,
/// not by the fluid's, and the block's `level` gives source and flowing as water's does.
/// Registers into a table of its own, leaving the process's fluid table alone.
#[test]
fn a_liquid_block_with_its_own_id_names_its_fluid() {
    let mut table = Vec::new();
    let essence = register_in(
        &mut table,
        ModFluidType {
            id: "blockname:essence_fluid".into(),
            flowing_id: "blockname:flowing_essence_fluid".into(),
            block_id: "blockname:essence_block".into(),
            bucket: None,
            rules: ModFluidRules {
                tick_delay: 5,
                drop_off: 1,
                slope_find_distance: 4,
                converts_to_source: false,
            },
        },
    )
    .unwrap();
    assert_eq!(
        of_block_name_in(&table, "blockname:essence_block"),
        Some(essence)
    );
    assert_eq!(of_block_name_in(&table, "blockname:essence_fluid"), None);
    assert_eq!(named_in(&table, "blockname:essence_fluid"), Some(essence));
    assert_eq!(named_in(&table, "blockname:essence_block"), None);
    let block = |name: &str, level: &str| BlockState {
        name: name.into(),
        properties: [("level".to_owned(), level.to_owned())]
            .into_iter()
            .collect(),
    };
    let lookup = |name: &str| of_block_name_in(&table, name);
    let source =
        FluidState::from_block_with(&block("blockname:essence_block", "0"), lookup).unwrap();
    assert_eq!(source.kind, FluidKind::Mod(essence));
    let flowing =
        FluidState::from_block_with(&block("blockname:essence_block", "3"), lookup).unwrap();
    assert_eq!(flowing.kind, FluidKind::ModFlowing(essence));
    let own_id =
        FluidState::from_block_with(&block("blockname:essence_fluid", "0"), lookup).unwrap();
    assert_eq!(
        own_id.kind,
        FluidKind::Empty,
        "the fluid's own id is no liquid block"
    );
}

#[test]
fn fluid_registration_refuses_collisions_and_capacity_atomically() {
    let a = oil("refusal:oil", "refusal:flowing_oil").get();
    let before = mod_fluids();
    let mut collision = a.clone();
    collision.id = a.flowing_id.clone();
    collision.flowing_id = "refusal:flowing_flowing_oil".into();
    assert_eq!(
        register_mod_fluid(collision),
        Err(ModFluidRegistrationError::NameCollision)
    );
    for (id, _) in before {
        for kind in [FluidKind::Mod(id), FluidKind::ModFlowing(id)] {
            assert_eq!(FluidKind::from_name(kind.name()), Some(kind));
        }
    }
    // The last representable id is valid, and replacement works at capacity.
    let mut almost_full = vec![a; usize::from(u16::MAX)];
    let mut last = a.clone();
    last.id = "refusal:last".into();
    last.flowing_id = "refusal:flowing_last".into();
    assert_eq!(
        register_in(&mut almost_full, last.clone()),
        Ok(ModFluid(u16::MAX))
    );
    assert_eq!(register_in(&mut almost_full, last), Ok(ModFluid(u16::MAX)));
    // A full process-lifetime table, even if only one fluid is live now.
    let mut table = vec![a; 65536];
    let snapshot = table.clone();
    let mut next = a.clone();
    next.id = "refusal:new".into();
    next.flowing_id = "refusal:flowing_new".into();
    assert_eq!(
        register_in(&mut table, next),
        Err(ModFluidRegistrationError::Capacity)
    );
    assert_eq!(table, snapshot);
    table.truncate(1);
    assert_eq!(register_in(&mut table, a.clone()), Ok(ModFluid(0)));
}

#[test]
fn fluid_shape_cache_keeps_each_registry_entry_separate() {
    use sunrise_core::position::BlockPos;
    struct Above(FluidState);
    impl FluidHeightWorld for Above {
        type Error = std::convert::Infallible;
        fn fluid(&mut self, _: [i32; 3]) -> Result<FluidState, Self::Error> {
            Ok(self.0)
        }
        fn sturdy_down(&mut self, _: [i32; 3]) -> Result<bool, Self::Error> {
            Ok(false)
        }
    }
    let a = FluidState::new(FluidKind::Mod(oil("shape:a", "shape:flowing_a")), 8, false);
    let b = FluidState::new(FluidKind::Mod(oil("shape:b", "shape:flowing_b")), 8, false);
    let water = FluidState::new(FluidKind::Water, 8, false);
    for order in [[a, water, b], [water, b, a], [b, a, water]] {
        let mut cache = crate::fluid_shape::FluidShapeCache::default();
        for state in order {
            let above = if state == a { a } else { FluidState::EMPTY };
            let expected = if state == a {
                1.0
            } else {
                f64::from(8.0_f32 / 9.0)
            };
            let shape = cache
                .shape(&mut Above(above), state, BlockPos::new(0, 0, 0))
                .unwrap();
            assert_eq!(
                shape.bounds().unwrap().max(sunrise_core::geometry::Axis::Y),
                expected
            );
        }
    }
}

fn block(name: &str, level: u8) -> BlockState {
    BlockState {
        name: name.into(),
        properties: [("level".to_string(), level.to_string())].into(),
    }
}

#[test]
fn a_mod_fluids_block_states_read_as_vanilla_liquids_do() {
    let fluid = oil("test:oil", "test:flowing_oil");
    let source = FluidState::from_block(&block("test:oil", 0)).unwrap();
    assert_eq!(source.kind(), FluidKind::Mod(fluid));
    assert!(source.is_source());
    let flowing = FluidState::from_block(&block("test:oil", 3)).unwrap();
    assert_eq!(flowing.kind(), FluidKind::ModFlowing(fluid));
    assert_eq!((flowing.amount(), flowing.falling()), (5, false));
    let falling = FluidState::from_block(&block("test:oil", 8)).unwrap();
    assert_eq!((falling.amount(), falling.falling()), (8, true));
    assert_eq!(
        FluidState::from_block(&block("test:other", 0)).unwrap(),
        FluidState::EMPTY
    );
}

#[test]
fn a_mod_fluid_is_its_own_family_and_in_no_vanilla_tag() {
    let a = oil("test:a", "test:flowing_a");
    let b = oil("test:b", "test:flowing_b");
    assert!(FluidKind::Mod(a).same_family(FluidKind::ModFlowing(a)));
    assert!(!FluidKind::Mod(a).same_family(FluidKind::Mod(b)));
    assert!(!FluidKind::Mod(a).same_family(FluidKind::Water));
    assert!(!FluidKind::Water.same_family(FluidKind::ModFlowing(a)));
    assert_eq!(FluidKind::Mod(a).mask(), 0);
}

#[test]
fn vanilla_registry_ids_and_flowing_aliases_match_26_4() {
    for (id, kind) in FluidKind::ALL.into_iter().enumerate() {
        assert_eq!(kind.tick_id(), id as u32);
        assert_eq!(kind.vanilla_index(), Some(id as u8));
        assert_eq!(kind.mask(), 1 << id);
        assert_eq!(FluidKind::from_tick_id(id as u32), Some(kind));
    }
    assert_eq!(
        FluidKind::ALL,
        [FluidKind::Empty, FluidKind::Water, FluidKind::Lava]
    );
    for (flowing, source, id, name) in [
        (
            FluidKind::FlowingWater,
            FluidKind::Water,
            1,
            "minecraft:water",
        ),
        (FluidKind::FlowingLava, FluidKind::Lava, 2, "minecraft:lava"),
    ] {
        assert_eq!(flowing.name(), name);
        assert_eq!(flowing.vanilla_index(), Some(id));
        assert_eq!(flowing.tick_id(), id as u32);
        assert_eq!(flowing.mask(), source.mask());
        assert_eq!(FluidKind::from_name(name), Some(source));
        assert_eq!(FluidKind::from_tick_id(id as u32), Some(source));
    }
    assert_eq!(FluidKind::from_name("minecraft:flowing_water"), None);
    assert_eq!(FluidKind::from_name("minecraft:flowing_lava"), None);
    let fluid = oil("test:round", "test:flowing_round");
    for kind in [FluidKind::Mod(fluid), FluidKind::ModFlowing(fluid)] {
        assert_eq!(FluidKind::from_name(kind.name()), Some(kind));
        assert_eq!(FluidKind::from_tick_id(kind.tick_id()), Some(kind));
        assert_eq!(kind.vanilla_index(), None);
    }
    assert_eq!(FluidKind::from_tick_id(u32::MAX), None);
    assert_eq!(FluidKind::from_name("test:unregistered"), None);
}

#[test]
fn fluid_states_match_26_4_source_level_properties() {
    let cases = [
        (
            r#"{"id":"minecraft:water","properties":{"source":"true","level":"8"}}"#,
            FluidState::new(FluidKind::Water, 8, false),
        ),
        (
            r#"{"id":"minecraft:water","properties":{"source":"false","level":"4"}}"#,
            FluidState::new(FluidKind::FlowingWater, 4, false),
        ),
        (
            r#"{"id":"minecraft:water","properties":{"source":"false","level":"8"}}"#,
            FluidState::new(FluidKind::FlowingWater, 8, true),
        ),
        (
            r#"{"id":"minecraft:lava","properties":{"source":"true","level":"8"}}"#,
            FluidState::new(FluidKind::Lava, 8, false),
        ),
        (
            r#"{"id":"minecraft:lava","properties":{"source":"false","level":"4"}}"#,
            FluidState::new(FluidKind::FlowingLava, 4, false),
        ),
    ];
    for (json, expected) in cases {
        let decoded = FluidState::from_json(json).unwrap();
        assert_eq!(decoded, expected);
        let serialized: serde_json::Value =
            serde_json::from_str(&decoded.to_json().unwrap()).unwrap();
        let expected: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(serialized, expected);
    }
}

#[test]
fn a_fluid_without_properties_decodes_to_its_default_source() {
    for (id, kind) in [
        ("minecraft:water", FluidKind::Water),
        ("lava", FluidKind::Lava),
    ] {
        for json in [
            format!(r#"{{"id":"{id}"}}"#),
            format!(r#"{{"id":"{id}","properties":{{}}}}"#),
        ] {
            let state = FluidState::from_json(&json).unwrap();
            assert_eq!(state, FluidState::new(kind, 8, false), "{json}");
        }
    }
    assert_eq!(
        FluidState::from_json(r#"{"id":"minecraft:empty"}"#).unwrap(),
        FluidState::EMPTY
    );
    let oil = oil("default:oil", "default:flowing_oil");
    assert_eq!(
        FluidState::from_json(r#"{"id":"default:oil"}"#).unwrap(),
        FluidState::new(FluidKind::Mod(oil), 8, false)
    );
}

#[test]
fn a_removed_flowing_id_is_an_error_that_names_it() {
    for id in ["minecraft:flowing_water", "minecraft:flowing_lava"] {
        let error = FluidState::from_json(&format!(r#"{{"id":"{id}"}}"#)).unwrap_err();
        assert!(error.to_string().contains(id), "{error}");
    }
}

#[test]
fn registry_entries_and_checked_parts_tell_sources_from_flowing_states() {
    let water = |amount, falling| FluidState::of_entry(FluidKind::Water, amount, falling).kind();
    assert_eq!(water(8, false), FluidKind::Water);
    assert_eq!(water(8, true), FluidKind::FlowingWater);
    assert_eq!(water(7, false), FluidKind::FlowingWater);
    assert_eq!(
        FluidState::of_entry(FluidKind::Empty, 0, false),
        FluidState::EMPTY
    );

    let checked = |amount, falling, source| {
        FluidState::checked(FluidKind::Lava, amount, falling, source).map(FluidState::kind)
    };
    assert_eq!(checked(8, false, true), Some(FluidKind::Lava));
    assert_eq!(checked(8, true, false), Some(FluidKind::FlowingLava));
    assert_eq!(checked(3, false, false), Some(FluidKind::FlowingLava));
    for (amount, falling, source) in [
        (3, false, true),
        (8, true, true),
        (3, true, false),
        (8, false, false),
        (0, false, false),
        (9, false, false),
    ] {
        assert_eq!(checked(amount, falling, source), None);
    }
    let oil = oil("checked:oil", "checked:flowing_oil");
    let flowing = FluidState::checked(FluidKind::ModFlowing(oil), 3, false, false).unwrap();
    assert_eq!(flowing.kind(), FluidKind::ModFlowing(oil));
    assert_eq!(
        FluidState::checked(FluidKind::Mod(oil), 3, false, false),
        None
    );
}

#[test]
fn a_waterlogged_copper_grate_holds_a_source_that_does_not_fall() {
    let grate = BlockState {
        name: "minecraft:copper_grate".into(),
        properties: [("waterlogged".to_string(), "true".to_string())].into(),
    };
    assert_eq!(FluidState::from_block(&grate).unwrap(), FluidState::WATER);
}

#[test]
fn fluid_set_registry_membership_covers_both_flowing_states() {
    let water = FluidSet::from_iter([FluidKind::Water]);
    assert!(water.contains(FluidKind::Water));
    assert!(water.contains(FluidKind::FlowingWater));
    assert_eq!(water.indices(), [1]);

    let lava = FluidSet::from_iter([FluidKind::FlowingLava]);
    assert!(lava.contains(FluidKind::Lava));
    assert!(lava.contains(FluidKind::FlowingLava));
    assert_eq!(lava.indices(), [2]);
}

#[test]
fn registering_an_id_again_keeps_its_number_and_a_saved_state_decodes_by_name() {
    let first = oil("test:again", "test:flowing_again");
    assert_eq!(oil("test:again", "test:flowing_again"), first);
    let state = FluidState::new(FluidKind::ModFlowing(first), 3, false);
    let json = state.to_json().unwrap();
    assert!(json.contains("test:flowing_again"));
    assert_eq!(FluidState::from_json(&json).unwrap(), state);
    let bytes = postcard::to_allocvec(&FluidKind::Mod(first)).unwrap();
    assert_eq!(
        postcard::from_bytes::<FluidKind>(&bytes).unwrap(),
        FluidKind::Mod(first)
    );
}
