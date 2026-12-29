//! Expected values: `DataFixers.getDataFixer()` of the 26.4 server jar on the same inputs. The
//! entities of before 1.13 were fixed inside a chunk, where a dropped field does not come back.
use super::tests::snbt;
use super::*;

/// `(from, to, input, expected)` for one type.
fn check(ty: Ty, cases: &[(i32, i32, &str, &str)]) {
    for (from, to, input, expected) in cases {
        let mut data = snbt(input);
        update(ty, &mut data, *from, *to);
        assert_eq!(data, snbt(expected), "{ty:?} {from} -> {to}: {input}");
    }
}

#[test]
fn chunks_below_and_at_the_biomes_status_keep_their_status() {
    check(
        Ty::Chunk,
        &[
            (
                5115,
                5116,
                r#"{Status:"minecraft:empty"}"#,
                r#"{status:"minecraft:empty"}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"structure_references"}"#,
                r#"{status:"structure_references"}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"biomes",sections:[{Y:0b,biomes:{palette:["plains"],data:[L;1L]}}]}"#,
                r#"{status:"minecraft:noise_biomes",sections:[{Y:0b,noise_biomes:{palette:["minecraft:plains"],data:[L;1L]}}]}"#,
            ),
            (5115, 5116, "{xPos:1}", "{xPos:1}"),
            (5115, 5116, "{Status:3}", "{status:3}"),
        ],
    );
}

#[test]
fn chunks_past_the_biomes_status_go_back_and_run_it_again() {
    check(
        Ty::Chunk,
        &[
            (
                5115,
                5116,
                r#"{Status:"full",sections:[{Y:0b,biomes:{palette:["minecraft:plains"]},block_states:{palette:[{id:"minecraft:stone"}]}},{Y:1b}]}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:full",statuses_to_rerun:["minecraft:biomes"]},
                    sections:[{Y:0b,noise_biomes:{palette:["minecraft:plains"]},block_states:{palette:[{id:"minecraft:stone"}]}},{Y:1b}]}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"minecraft:terrain"}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:terrain",statuses_to_rerun:["minecraft:biomes"]}}"#,
            ),
            // Biomes that are no container are dropped; a list with a bad section is left alone.
            (
                5115,
                5116,
                r#"{Status:"minecraft:empty",sections:[{Y:0b,biomes:5},{Y:1b,biomes:{}}]}"#,
                r#"{status:"minecraft:empty",sections:[{Y:0b},{Y:1b,noise_biomes:{}}]}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"minecraft:empty",sections:[5,{biomes:{}}]}"#,
                r#"{status:"minecraft:empty",sections:[5,{biomes:{}}]}"#,
            ),
        ],
    );
}

#[test]
fn below_zero_retrogen_lists_the_statuses_to_run_again() {
    check(
        Ty::Chunk,
        &[
            (
                5115,
                5116,
                r#"{Status:"minecraft:empty",below_zero_retrogen:{target_status:"minecraft:spawn",missing_bedrock:[L;1L,2L]}}"#,
                r#"{status:"minecraft:empty",retrogen:{target_status:"minecraft:spawn",missing_bedrock:[L;1L,2L],has_below_zero_retrogen:1b,
                    statuses_to_rerun:["minecraft:structure_starts","minecraft:structure_references","minecraft:noise_biomes","minecraft:biomes",
                    "minecraft:terrain","minecraft:features","minecraft:initialize_light","minecraft:light","minecraft:spawn"]}}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"minecraft:biomes",below_zero_retrogen:{target_status:"minecraft:features"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:features",has_below_zero_retrogen:1b,
                    statuses_to_rerun:["minecraft:biomes","minecraft:terrain","minecraft:features"]}}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"minecraft:terrain",below_zero_retrogen:{target_status:"minecraft:light"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:light",has_below_zero_retrogen:1b,
                    statuses_to_rerun:["minecraft:biomes","minecraft:features","minecraft:initialize_light","minecraft:light"]}}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"minecraft:spawn",below_zero_retrogen:{target_status:"minecraft:spawn"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:spawn",has_below_zero_retrogen:1b,statuses_to_rerun:["minecraft:biomes"]}}"#,
            ),
            (
                5115,
                5116,
                r#"{Status:"minecraft:terrain",below_zero_retrogen:{target_status:"minecraft:empty"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:empty",has_below_zero_retrogen:1b,statuses_to_rerun:[]}}"#,
            ),
        ],
    );
}

#[test]
fn blending_data_is_made_at_5122_from_the_new_keys() {
    check(
        Ty::Chunk,
        &[
            // The fix no longer runs at 4997.
            (
                4996,
                5000,
                r#"{Status:"minecraft:full",blending_data:{a:1},__context:{dimension:"minecraft:overworld"}}"#,
                r#"{Status:"minecraft:full",blending_data:{a:1},__context:{dimension:"minecraft:overworld"}}"#,
            ),
            (
                5118,
                5122,
                r#"{status:"minecraft:full",blending_data:{a:1},__context:{dimension:"minecraft:overworld"}}"#,
                r#"{status:"minecraft:full",blending_data:{min_section:-4,max_section:20},__context:{dimension:"minecraft:overworld"}}"#,
            ),
            (
                5118,
                5122,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:full"},__context:{dimension:"minecraft:overworld"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:full"},blending_data:{min_section:-4,max_section:20},__context:{dimension:"minecraft:overworld"}}"#,
            ),
            (
                5118,
                5122,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"full",has_below_zero_retrogen:1b},__context:{dimension:"minecraft:overworld"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"full",has_below_zero_retrogen:1b},blending_data:{min_section:0,max_section:16},__context:{dimension:"minecraft:overworld"}}"#,
            ),
            (
                5118,
                5122,
                r#"{status:"minecraft:noise_biomes",blending_data:{a:1},retrogen:{target_status:"biomes"},__context:{dimension:"minecraft:overworld"}}"#,
                r#"{status:"minecraft:noise_biomes",retrogen:{target_status:"biomes"},__context:{dimension:"minecraft:overworld"}}"#,
            ),
            (
                5118,
                5122,
                r#"{status:"minecraft:full",blending_data:{a:1},__context:{dimension:"minecraft:the_nether"}}"#,
                r#"{status:"minecraft:full",__context:{dimension:"minecraft:the_nether"}}"#,
            ),
        ],
    );
}

#[test]
fn flowing_fluids_of_ticks_take_the_source_name() {
    check(
        Ty::Chunk,
        &[
            (
                5122,
                5123,
                r#"{fluid_ticks:[{i:"minecraft:flowing_water",x:1,t:3},{i:"flowing_lava"},{i:"minecraft:lava"},{i:"mod:f"}],
                    UpgradeData:{neighbor_fluid_ticks:[{i:"flowing_water"}],neighbor_block_ticks:[{i:"stone"}],Sides:3b},block_ticks:[{i:"minecraft:flowing_water"}]}"#,
                r#"{fluid_ticks:[{i:"minecraft:water",x:1,t:3},{i:"minecraft:lava"},{i:"minecraft:lava"},{i:"mod:f"}],
                    UpgradeData:{neighbor_fluid_ticks:[{i:"minecraft:water"}],neighbor_block_ticks:[{i:"minecraft:stone"}],Sides:3b},block_ticks:[{i:"minecraft:flowing_water"}]}"#,
            ),
            // One tick without a name leaves its whole list untyped.
            (
                5122,
                5123,
                r#"{fluid_ticks:[{i:"minecraft:flowing_water"},{x:2}],block_ticks:[{i:"stone"},{x:1}]}"#,
                r#"{fluid_ticks:[{i:"minecraft:flowing_water"},{x:2}],block_ticks:[{i:"stone"},{x:1}]}"#,
            ),
            (
                5123,
                5136,
                r#"{fluid_ticks:[{i:"flowing_water"}]}"#,
                r#"{fluid_ticks:[{i:"minecraft:flowing_water"}]}"#,
            ),
        ],
    );
}

#[test]
fn whole_chunks_of_1_21_4_and_26_3_reach_the_26_4_keys() {
    let mut chunk = snbt(
        r#"{DataVersion:5023,Status:"minecraft:full",blending_data:{old_noise:1b},
            sections:[{Y:0b,biomes:{palette:["minecraft:plains"]},block_states:{palette:[{id:"minecraft:stone"}]}}],
            block_entities:[{id:"minecraft:barrel",Items:[{Slot:0b,id:"minecraft:apple",count:1,components:{"minecraft:consumable":{}}}]}],
            fluid_ticks:[{i:"minecraft:flowing_water",x:1,y:2,z:3,t:5,p:0}]}"#,
    );
    update_chunk(&mut chunk, "minecraft:the_nether", Some("minecraft:noise"));
    assert_eq!(
        chunk,
        snbt(
            r#"{DataVersion:5136,status:"minecraft:noise_biomes",retrogen:{target_status:"minecraft:full",statuses_to_rerun:["minecraft:biomes"]},
                sections:[{Y:0b,noise_biomes:{palette:["minecraft:plains"]},block_states:{palette:[{id:"minecraft:stone"}]}}],
                block_entities:[{id:"minecraft:barrel",Items:[{Slot:0b,id:"minecraft:apple",count:1,components:{"minecraft:consumable":{sound:"minecraft:entity.generic.eat"}}}]}],
                fluid_ticks:[{i:"minecraft:water",x:1,y:2,z:3,t:5,p:0}]}"#
        )
    );
    let mut chunk = snbt(
        r#"{DataVersion:4000,Status:"minecraft:noise",below_zero_retrogen:{target_status:"minecraft:spawn"},
            sections:[{Y:0b,biomes:{palette:["minecraft:plains"]},block_states:{palette:[{Name:"minecraft:stone"}]}}]}"#,
    );
    update_chunk(&mut chunk, "minecraft:overworld", Some("minecraft:noise"));
    assert_eq!(
        chunk,
        snbt(
            r#"{DataVersion:5136,status:"minecraft:noise_biomes",blending_data:{min_section:0,max_section:16},
                retrogen:{target_status:"minecraft:spawn",has_below_zero_retrogen:1b,
                statuses_to_rerun:["minecraft:biomes","minecraft:terrain","minecraft:features","minecraft:initialize_light","minecraft:light","minecraft:spawn"]},
                sections:[{Y:0b,noise_biomes:{palette:["minecraft:plains"]},block_states:{palette:[{id:"minecraft:stone"}]}}]}"#
        )
    );
}

#[test]
fn default_sounds_are_written_out_in_every_nested_stack() {
    check(
        Ty::DataComponents,
        &[
            (
                5124,
                5125,
                r#"{"minecraft:consumable":{},"minecraft:equippable":{slot:"head"}}"#,
                r#"{"minecraft:consumable":{sound:"minecraft:entity.generic.eat"},
                    "minecraft:equippable":{slot:"head",equip_sound:"minecraft:item.armor.equip_generic",shearing_sound:"minecraft:item.shears.snip"}}"#,
            ),
            (
                5124,
                5125,
                r#"{"minecraft:consumable":{sound:"x"},"minecraft:equippable":{equip_sound:{sound_id:"a"}}}"#,
                r#"{"minecraft:consumable":{sound:"x"},"minecraft:equippable":{equip_sound:{sound_id:"a"},shearing_sound:"minecraft:item.shears.snip"}}"#,
            ),
            (
                5124,
                5125,
                r#"{"!minecraft:consumable":{},"minecraft:equippable":5}"#,
                r#"{"!minecraft:consumable":{},"minecraft:equippable":5}"#,
            ),
            // At 5125 an omitted sound is silent.
            (
                5125,
                5136,
                r#"{"minecraft:consumable":{}}"#,
                r#"{"minecraft:consumable":{}}"#,
            ),
        ],
    );
    check(
        Ty::ItemStack,
        &[(
            5124,
            5125,
            r#"{id:"minecraft:shulker_box",count:1,components:{
                "minecraft:container":[{slot:3,item:{id:"minecraft:bundle",count:1,components:{
                    "minecraft:bundle_contents":[{id:"minecraft:apple",count:1,components:{"minecraft:consumable":{}}}]}}}],
                "minecraft:use_remainder":{id:"minecraft:bowl",components:{"minecraft:consumable":{}}}}}"#,
            r#"{id:"minecraft:shulker_box",count:1,components:{
                "minecraft:container":[{slot:3,item:{id:"minecraft:bundle",count:1,components:{
                    "minecraft:bundle_contents":[{id:"minecraft:apple",count:1,components:{"minecraft:consumable":{sound:"minecraft:entity.generic.eat"}}}]}}}],
                "minecraft:use_remainder":{id:"minecraft:bowl",components:{"minecraft:consumable":{sound:"minecraft:entity.generic.eat"}}}}}"#,
        )],
    );
    check(
        Ty::Entity,
        &[(
            5121,
            5125,
            r#"{id:"minecraft:ice_ball",Item:{id:"apple",count:1,components:{"minecraft:consumable":{}}}}"#,
            r#"{id:"minecraft:ice_ball",Item:{id:"minecraft:apple",count:1,components:{"minecraft:consumable":{sound:"minecraft:entity.generic.eat"}}}}"#,
        )],
    );
}

#[test]
fn component_ids_follow_into_removals_and_hidden_components() {
    check(
        Ty::DataComponents,
        &[
            (
                4063,
                4064,
                r#"{"minecraft:fire_resistant":{},"!minecraft:fire_resistant":{},"!damage":{},
                    "minecraft:tooltip_display":{hidden_components:["minecraft:fire_resistant","trim",4]}}"#,
                r##"{"minecraft:damage_resistant":{types:"#minecraft:is_fire"},"!minecraft:damage_resistant":{},"!minecraft:damage":{},
                    "minecraft:tooltip_display":{hidden_components:["minecraft:damage_resistant","minecraft:trim",4]}}"##,
            ),
            (
                4063,
                4064,
                r#"{damage:3,"minecraft:tooltip_display":{hidden_components:"trim"}}"#,
                r#"{damage:3,"minecraft:tooltip_display":{hidden_components:"trim"}}"#,
            ),
            (
                3819,
                3820,
                r#"{"!minecraft:lodestone_target":{}}"#,
                r#"{"!minecraft:lodestone_tracker":{}}"#,
            ),
            (
                4648,
                4649,
                r#"{"minecraft:consumable":{animation:"spear"},"!consumable":{}}"#,
                r#"{"minecraft:consumable":{animation:"trident"},"!minecraft:consumable":{}}"#,
            ),
            (
                5006,
                5007,
                r#"{"minecraft:swing_animation":{type:"stab"},"!swing_animation":{},damage:4,
                    "minecraft:tooltip_display":{hidden_components:["minecraft:trim","swing_animation","damage"]}}"#,
                r#"{"minecraft:attack_animation":{type:"stab"},"minecraft:interact_animation":{type:"stab"},
                    "!minecraft:attack_animation":{},"!minecraft:interact_animation":{},"minecraft:damage":4,
                    "minecraft:tooltip_display":{hidden_components:["minecraft:trim","minecraft:attack_animation","minecraft:interact_animation","minecraft:damage"]}}"#,
            ),
            // The attack animation already there comes later in the map's order and stays.
            (
                5006,
                5007,
                r#"{"minecraft:swing_animation":{type:"a"},"minecraft:attack_animation":{type:"b"}}"#,
                r#"{"minecraft:attack_animation":{type:"b"},"minecraft:interact_animation":{type:"a"}}"#,
            ),
            (
                5007,
                5008,
                r#"{"minecraft:map_color":5,"!minecraft:map_color":{},"minecraft:damage":1,
                    "minecraft:tooltip_display":{hidden_components:["minecraft:map_color","minecraft:trim"],hide_tooltip:0b}}"#,
                r#"{"minecraft:damage":1,"minecraft:tooltip_display":{hidden_components:["minecraft:trim"],hide_tooltip:0b}}"#,
            ),
            // `RemoveBlockTransformerComponentFix` removes the component alone.
            (
                5013,
                5014,
                r#"{"minecraft:block_transformer":{},"!minecraft:block_transformer":{}}"#,
                r#"{"!minecraft:block_transformer":{}}"#,
            ),
        ],
    );
    check(
        Ty::ItemStack,
        &[(
            5006,
            5008,
            r#"{id:"minecraft:bundle",count:1,components:{"minecraft:bundle_contents":[
                {id:"minecraft:filled_map",count:1,components:{"minecraft:map_color":5,"!minecraft:swing_animation":{}}}]}}"#,
            r#"{id:"minecraft:bundle",count:1,components:{"minecraft:bundle_contents":[
                {id:"minecraft:filled_map",count:1,components:{"!minecraft:attack_animation":{},"!minecraft:interact_animation":{}}}]}}"#,
        )],
    );
}

#[test]
fn a_locator_bar_icon_takes_its_style_in_place() {
    let cases = [
        (
            4423,
            4424,
            r#"{id:"minecraft:pig",locator_bar_icon:{color:3},Health:4.0f}"#,
            r#"{id:"minecraft:pig",locator_bar_icon:{color:3,style:"minecraft:default"},Health:4.0f}"#,
        ),
        (
            4423,
            4424,
            r#"{id:"minecraft:pig",Health:4.0f}"#,
            r#"{id:"minecraft:pig",Health:4.0f}"#,
        ),
    ];
    check(Ty::Player, &cases);
    check(Ty::Entity, &cases);
}

#[test]
fn ids_are_namespaced_without_a_validity_check() {
    check(
        Ty::Chunk,
        &[(
            5015,
            5016,
            r#"{sections:[{biomes:{palette:["UPPER",":x","a:B c",""]}}]}"#,
            r#"{sections:[{biomes:{palette:["minecraft:UPPER","minecraft:x","a:B c","minecraft:"]}}]}"#,
        )],
    );
    assert_eq!(dynamic::namespaced("DUMMY"), "DUMMY");
    let same = |name: &str| format!(r#"{{CriteriaName:"{name}"}}"#);
    for (name, fixed) in [
        (
            "minecraft.custom:minecraft.jump",
            "minecraft.custom:minecraft.jump",
        ),
        (
            "minecraft.custom:minecraft.Jump Now",
            "minecraft.custom:minecraft.Jump Now",
        ),
        ("custom:.jump", "minecraft.custom:minecraft.jump"),
        ("a:b:c", "minecraft.a:minecraft.b:c"),
        ("minecraft.killed:mod.a.b", "minecraft.killed:mod.a.b"),
        ("Team Kill", "Team Kill"),
    ] {
        check(
            Ty::Objective,
            &[(5124, 5125, same(name).as_str(), same(fixed).as_str())],
        );
    }
}

#[test]
fn legacy_fixes_drop_what_they_read() {
    check(
        Ty::Entity,
        &[
            (
                501,
                502,
                r#"{id:"Zombie",IsVillager:1b}"#,
                r#"{id:"Zombie",ZombieType:1}"#,
            ),
            (
                501,
                502,
                r#"{id:"Zombie",IsVillager:1b,VillagerProfession:4}"#,
                r#"{id:"Zombie",ZombieType:5,VillagerProfession:4}"#,
            ),
            (
                501,
                502,
                r#"{id:"Zombie",IsVillager:1b,VillagerProfession:5}"#,
                r#"{id:"Zombie",ZombieType:0,VillagerProfession:5}"#,
            ),
            (
                501,
                502,
                r#"{id:"Zombie",IsVillager:1b,ZombieType:6}"#,
                r#"{id:"Zombie",ZombieType:6}"#,
            ),
            (
                501,
                702,
                r#"{id:"Zombie",IsVillager:1b,VillagerProfession:4}"#,
                r#"{id:"ZombieVillager",Profession:4,VillagerProfession:4}"#,
            ),
            (
                109,
                110,
                r#"{id:"EntityHorse",Saddle:1b,Type:0}"#,
                r#"{id:"EntityHorse",Type:0,SaddleItem:{id:"minecraft:saddle",Count:1b,Damage:0s}}"#,
            ),
            (
                109,
                110,
                r#"{id:"EntityHorse",Saddle:0b}"#,
                r#"{id:"EntityHorse",Saddle:0b}"#,
            ),
        ],
    );
    check(
        Ty::ItemStack,
        &[
            (
                812,
                813,
                r#"{id:"minecraft:shulker_box",tag:{BlockEntityTag:{Color:3,Items:[{Slot:1b,id:"minecraft:shulker_box",tag:{BlockEntityTag:{Color:5}}}]}}}"#,
                r#"{id:"minecraft:light_blue_shulker_box",tag:{BlockEntityTag:{id:"minecraft:shulker_box",Items:[
                    {Slot:1b,id:"minecraft:lime_shulker_box",tag:{BlockEntityTag:{id:"minecraft:shulker_box"}}}]}}}"#,
            ),
            // Without a colour the item keeps its name.
            (
                812,
                813,
                r#"{id:"minecraft:shulker_box",tag:{BlockEntityTag:{Items:[]}}}"#,
                r#"{id:"minecraft:shulker_box",tag:{BlockEntityTag:{id:"minecraft:shulker_box",Items:[]}}}"#,
            ),
        ],
    );
    check(
        Ty::Particle,
        &[(
            3817,
            3818,
            r#""minecraft:item diamond{Damage:1}""#,
            r#"{type:"minecraft:item",item:{id:"minecraft:diamond",count:1}}"#,
        )],
    );
}

#[test]
#[ignore = "daily"]
fn an_item_names_what_it_holds_before_that_is_read() {
    check(
        Ty::ItemStack,
        &[
            (
                146,
                147,
                r#"{id:"minecraft:armor_stand",tag:{EntityTag:{Silent:1b}}}"#,
                r#"{id:"minecraft:armor_stand",tag:{EntityTag:{id:"ArmorStand"}}}"#,
            ),
            (
                109,
                705,
                r#"{id:"minecraft:mob_spawner",tag:{BlockEntityTag:{SpawnData:{id:"EntityHorse",Saddle:1b,Type:0}}}}"#,
                r#"{id:"minecraft:mob_spawner",tag:{BlockEntityTag:{id:"minecraft:mob_spawner",
                    SpawnData:{id:"minecraft:horse",SaddleItem:{id:"minecraft:saddle",Count:1b,Damage:0s}}}}}"#,
            ),
        ],
    );
}

#[test]
#[ignore = "daily"]
fn a_jukebox_record_id_goes_once_it_is_a_stack() {
    check(
        Ty::BlockEntity,
        &[
            (
                1450,
                1452,
                r#"{id:"minecraft:jukebox",Record:2256}"#,
                r#"{id:"minecraft:jukebox",RecordItem:{id:"minecraft:music_disc_13",Count:1b}}"#,
            ),
            (
                1450,
                1452,
                r#"{id:"minecraft:jukebox",Record:99999}"#,
                r#"{id:"minecraft:jukebox",Record:99999}"#,
            ),
        ],
    );
}
