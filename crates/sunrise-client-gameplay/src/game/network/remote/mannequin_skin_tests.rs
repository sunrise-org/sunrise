//! `ClientMannequin.getSkin`: a profile without textures wears a default skin, `DefaultPlayerSkin`'s
//! for its UUID. The default profile's UUID is nil.
use crate::game::client_side::native_entity_refs::tests::with_client_game;
use crate::game::client_side::native_render_pair_tests::spawn_entity;
use sunrise_protocol::{
    entity_data::{Profile, Value, serializer},
    packets::play::{self, Clientbound},
};
use sunrise_sim::store::classes_generated::MannequinC;

#[test]
#[ignore = "daily"]
fn a_mannequin_without_textures_wears_its_uuids_default_skin() {
    const WIRE: i32 = 77;
    with_client_game(|game| {
        game.with_here(|game, lp| {
            spawn_entity(game, lp, "minecraft:mannequin", WIRE, [0.5, 64.0, 0.5], 0);
            // Both a name and a UUID: nothing to ask the services.
            let profile = |uuid| Profile {
                name: Some("Bob".into()),
                uuid: Some(uuid),
                ..Default::default()
            };
            for (profile, skin, slim) in [
                (None, "entity/player/slim/alex", true),
                (Some(profile(15)), "entity/player/wide/steve", false),
                (Some(profile(3)), "entity/player/slim/kai", true),
            ] {
                if let Some(profile) = profile {
                    game.handle_packet(
                        lp,
                        Clientbound::SetEntityData(play::SetEntityData {
                            id: WIRE,
                            values: vec![(
                                MannequinC::DATA_PROFILE.index(),
                                serializer::RESOLVABLE_PROFILE,
                                Value::Profile(profile),
                            )],
                        }),
                    )
                    .unwrap();
                }
                game.update_remote_skins(lp);
                let mob = lp
                    .common
                    .lv
                    .bodies
                    .mobs
                    .iter()
                    .map(|(_, m)| m)
                    .find(|m| &*m.kind.id == "minecraft:mannequin")
                    .unwrap();
                assert_eq!((mob.skin.as_deref(), mob.slim), (Some(skin), slim));
            }
        })
    });
}
