//! `AvatarRenderer` draws a mannequin with the layers it gives another player: worn armour,
//! wings, and the arrows and stingers stuck in the body.
use crate::game::client_side::native_client_session::tests::logged_client;
use crate::game::client_side::native_entity_refs::tests::with_client_game;
use crate::game::client_side::remote_client::tick::previous_tests::add_entity;
use crate::game::{ClientGame, ClientTurn};
use sunrise_items::equipment::{ARMOR, CHEST};
use sunrise_items::items::ItemStack;
use sunrise_level::chunk::Chunk;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_protocol::packets::play::{self, Clientbound as C};

const ID: i32 = 94;

fn set_data(game: &mut ClientGame<'_>, lp: &mut ClientTurn, values: Vec<(u8, i32, Value)>) {
    let data = play::SetEntityData { id: ID, values };
    game.handle_packet(lp, C::SetEntityData(data)).unwrap();
}

/// The corners a `kind` draws bare, in iron armour, invisible in it, in an elytra after five
/// ticks, and with arrows and stingers stuck in it.
fn drawn(game: &mut ClientGame<'_>, lp: &mut ClientTurn, kind: &str) -> [Vec<[u32; 3]>; 5] {
    let key = add_entity(game, lp, ID, kind);
    let draw = |game: &mut ClientGame<'_>, lp: &mut ClientTurn| {
        game.prepare_entity_culling(lp);
        let mut out = Vec::new();
        game.mob_geometry(lp, glam::DVec3::new(2.5, 65.0, 8.5), 1.0, &mut out);
        out.iter().map(|v| v.pos.map(f32::to_bits)).collect()
    };
    let bare = draw(game, lp);
    let iron = ["boots", "leggings", "chestplate", "helmet"];
    for piece in iron {
        let stack = ItemStack::new(&format!("minecraft:iron_{piece}"), 1);
        let slot = match piece {
            "boots" => sunrise_items::equipment::FEET,
            "leggings" => sunrise_items::equipment::LEGS,
            "chestplate" => CHEST,
            _ => sunrise_items::equipment::HEAD,
        };
        let m = lp.common.lv.bodies.mobs.get_mut(key).unwrap();
        m.set_equipment_stack(slot, Some(stack));
    }
    let armored = draw(game, lp);
    set_data(game, lp, vec![(0, serializer::BYTE, Value::Byte(0x20))]);
    let invisible = draw(game, lp);
    set_data(game, lp, vec![(0, serializer::BYTE, Value::Byte(0))]);
    let m = lp.common.lv.bodies.mobs.get_mut(key).unwrap();
    for slot in ARMOR {
        m.set_equipment_stack(slot, None);
    }
    m.set_equipment_stack(CHEST, Some(ItemStack::new("minecraft:elytra", 1)));
    for _ in 0..5 {
        game.tick_remote_entities(lp, true);
    }
    let winged = draw(game, lp);
    let m = lp.common.lv.bodies.mobs.get_mut(key).unwrap();
    m.set_equipment_stack(CHEST, None);
    // LivingEntity.DATA_ARROW_COUNT_ID and DATA_STINGER_COUNT_ID.
    let stuck = [12, 13].map(|slot| (slot, serializer::INT, Value::Int(3)));
    set_data(game, lp, stuck.into());
    let stuck = draw(game, lp);
    let gone = play::RemoveEntities { ids: vec![ID] };
    game.handle_packet(lp, C::RemoveEntities(gone)).unwrap();
    [bare, armored, invisible, winged, stuck]
}

#[test]
#[ignore = "daily"]
fn a_mannequin_draws_the_layers_a_player_does() {
    mod_platform::testing::with_mods(Default::default(), || {
        with_client_game(|game| {
            game.with_here(|game, lp| {
                let _server = logged_client(game, lp);
                let chunk = Chunk::empty(0, 0);
                let world = &mut lp.common.lv.world;
                game.client.streaming.insert_remote(world, chunk);
                let player = drawn(game, lp, "minecraft:player");
                let mannequin = drawn(game, lp, "minecraft:mannequin");
                let [bare, armored, invisible, winged, stuck] = player.each_ref().map(Vec::len);
                assert_eq!(
                    armored,
                    bare + invisible,
                    "invisible, only the armour draws"
                );
                assert!(invisible > 0 && winged > bare && stuck > bare);
                for (i, what) in ["bare", "armored", "invisible", "winged", "stuck"]
                    .iter()
                    .enumerate()
                {
                    assert_eq!(mannequin[i].len(), player[i].len(), "{what}");
                    assert!(mannequin[i] == player[i], "{what}: same corners");
                }
            })
        });
    });
}

/// Draws `ID` and returns its vertices.
fn vertices(
    game: &mut ClientGame<'_>,
    lp: &mut ClientTurn,
) -> Vec<sunrise_client_render::render_geometry::Vertex> {
    game.prepare_entity_culling(lp);
    let mut out = Vec::new();
    game.mob_geometry(lp, glam::DVec3::new(2.5, 65.0, 8.5), 1.0, &mut out);
    out
}

/// `ElytraAnimationState.tick` asks `isCrouching`, the pose: a mannequin never has the shift key flag.
#[test]
#[ignore = "daily"]
fn a_crouching_mannequins_wings_follow_its_pose() {
    mod_platform::testing::with_mods(Default::default(), || {
        with_client_game(|game| {
            game.with_here(|game, lp| {
                let _server = logged_client(game, lp);
                let chunk = Chunk::empty(0, 0);
                game.client
                    .streaming
                    .insert_remote(&mut lp.common.lv.world, chunk);
                let mut wings = |pose: i32| {
                    let key = add_entity(game, lp, ID, "minecraft:mannequin");
                    set_data(game, lp, vec![(6, serializer::POSE, Value::Id(pose))]);
                    let m = lp.common.lv.bodies.mobs.get_mut(key).unwrap();
                    m.set_equipment_stack(CHEST, Some(ItemStack::new("minecraft:elytra", 1)));
                    for _ in 0..40 {
                        game.tick_remote_entities(lp, true);
                    }
                    let m = lp.common.lv.bodies.mobs.get(key).unwrap();
                    let angles = m.extra.elytra.angles;
                    let drawn: Vec<_> = vertices(game, lp).iter().map(|v| v.pos).collect();
                    // The same angles standing: `ElytraModel` lowers a crouching wearer's wings by 3 pixels.
                    set_data(game, lp, vec![(6, serializer::POSE, Value::Id(0))]);
                    let up = vertices(game, lp);
                    let lowered = up.iter().zip(&drawn).map(|(v, at)| v.pos[1] - at[1]);
                    let lowered = lowered.fold(0.0_f32, f32::max);
                    let gone = play::RemoveEntities { ids: vec![ID] };
                    game.handle_packet(lp, C::RemoveEntities(gone)).unwrap();
                    (angles, lowered)
                };
                let (standing, standing_lowered) = wings(0);
                let (crouching, crouching_lowered) = wings(5);
                let pi = std::f32::consts::PI;
                for (angle, target) in standing.iter().zip([pi / 12.0, 0.0, -pi / 12.0]) {
                    assert!((angle - target).abs() < 1e-3, "standing: {standing:?}");
                }
                for (angle, target) in crouching
                    .iter()
                    .zip([pi * 2.0 / 9.0, 0.08726646, -pi / 4.0])
                {
                    assert!((angle - target).abs() < 1e-3, "crouching: {crouching:?}");
                }
                assert_eq!(standing_lowered, 0.0);
                let pixels = 3.0 / 16.0 * 0.9375;
                assert!(
                    (crouching_lowered - pixels).abs() < 1e-3,
                    "{crouching_lowered}"
                );
            })
        });
    });
}

/// `ClientMannequin.getSkin` is the profile's whole skin: `CapeLayer` draws its cape unless
/// `hidden_layers` has it, `WingsLayer` takes its elytra, else its cape, and
/// `ClientMannequin.tick` moves the point the cape trails.
#[test]
#[ignore = "daily"]
fn a_mannequin_wears_its_profiles_cape_and_elytra() {
    use sunrise_client::skins;
    use sunrise_core::profile::AccountProperty;
    use sunrise_protocol::entity_data::Profile;
    let cache = tempfile::tempdir().unwrap();
    for (hash, height) in [("skin1", 64), ("cape1", 32), ("wings1", 32)] {
        let digest = skins::location("", hash);
        let dir = cache.path().join(&digest[..2]);
        std::fs::create_dir_all(&dir).unwrap();
        let file = std::fs::File::create(dir.join(&digest)).unwrap();
        let mut encoder = png::Encoder::new(file, 64, height);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![255; 64 * height as usize * 4])
            .unwrap();
    }
    // `textures` with SKIN skin1 and CAPE cape1; the second with ELYTRA wings1 too.
    let profile = |with_elytra: bool| {
        let textures = if with_elytra {
            "eyJ0ZXh0dXJlcyI6eyJTS0lOIjp7InVybCI6Imh0dHBzOi8vdGV4dHVyZXMubWluZWNyYWZ0Lm5ldC90ZXh0dXJlL3NraW4xIn0sIkNBUEUiOnsidXJsIjoiaHR0cHM6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1cmUvY2FwZTEifSwiRUxZVFJBIjp7InVybCI6Imh0dHBzOi8vdGV4dHVyZXMubWluZWNyYWZ0Lm5ldC90ZXh0dXJlL3dpbmdzMSJ9fX0="
        } else {
            "eyJ0ZXh0dXJlcyI6eyJTS0lOIjp7InVybCI6Imh0dHBzOi8vdGV4dHVyZXMubWluZWNyYWZ0Lm5ldC90ZXh0dXJlL3NraW4xIn0sIkNBUEUiOnsidXJsIjoiaHR0cHM6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1cmUvY2FwZTEifX19"
        };
        Value::Profile(Profile {
            properties: vec![AccountProperty {
                name: "textures".into(),
                value: textures.into(),
                signature: None,
            }],
            ..Default::default()
        })
    };
    mod_platform::testing::with_mods(Default::default(), || {
        with_client_game(|game| {
            game.with_here(|game, lp| {
                let _server = logged_client(game, lp);
                *game.client.skin_downloads.0.borrow_mut() =
                    skins::Downloader::new(cache.path().to_owned());
                let chunk = Chunk::empty(0, 0);
                game.client
                    .streaming
                    .insert_remote(&mut lp.common.lv.world, chunk);
                let key = add_entity(game, lp, ID, "minecraft:mannequin");
                // `Mannequin`'s constructor shows every part, so a server always sends them.
                set_data(game, lp, vec![(16, serializer::BYTE, Value::Byte(0x7F))]);
                let wear = |game: &mut ClientGame<'_>, lp: &mut ClientTurn, elytra: bool| {
                    set_data(
                        game,
                        lp,
                        vec![(17, serializer::RESOLVABLE_PROFILE, profile(elytra))],
                    );
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
                    loop {
                        game.update_remote_skins(lp);
                        let m = lp.common.lv.bodies.mobs.get(key).unwrap();
                        if m.skin.is_some() && m.elytra.is_some() == elytra {
                            return (m.cape.clone(), m.elytra.clone());
                        }
                        assert!(std::time::Instant::now() < end, "the textures never came");
                        game.flush_skin_slots();
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                };
                let (cape, wings) = (
                    skins::cape_location("cape1"),
                    skins::location("elytra/", "wings1"),
                );
                let bare = vertices(game, lp).len();
                assert_eq!(wear(game, lp, false), (Some(cape.clone()), None));
                // One box: six faces of four corners.
                assert_eq!(vertices(game, lp).len(), bare + 24, "its cape");

                let uv = |game: &mut ClientGame<'_>, lp: &mut ClientTurn, sprite: &str| {
                    let rect = *game.client.gui.atlas.sprites.get(sprite).unwrap();
                    let drawn = vertices(game, lp);
                    assert!(drawn.len() > bare, "the wings");
                    drawn[bare..].iter().all(|v| {
                        (rect.u0..=rect.u1).contains(&v.uv[0])
                            && (rect.v0..=rect.v1).contains(&v.uv[1])
                    })
                };
                let m = lp.common.lv.bodies.mobs.get_mut(key).unwrap();
                m.set_equipment_stack(CHEST, Some(ItemStack::new("minecraft:elytra", 1)));
                assert!(uv(game, lp, &cape), "the wings take the cape");
                assert_eq!(wear(game, lp, true), (Some(cape), Some(wings.clone())));
                assert!(uv(game, lp, &wings), "the wings take the profile's elytra");

                // Every part but the cape shown (Avatar.DATA_PLAYER_MODE_CUSTOMISATION).
                set_data(game, lp, vec![(16, serializer::BYTE, Value::Byte(0x7E))]);
                assert_eq!(wear(game, lp, true), (None, Some(wings)));

                let cloak = |lp: &ClientTurn| {
                    let m = lp.common.lv.bodies.mobs.get(key).unwrap();
                    m.extra.avatar.cloak
                };
                game.tick_remote_entities(lp, true);
                let at = game
                    .client
                    .replica_store
                    .view()
                    .base(key)
                    .unwrap()
                    .position();
                let before = cloak(lp);
                game.tick_remote_entities(lp, true);
                for (i, at) in at.components().into_iter().enumerate() {
                    assert_eq!(cloak(lp)[i], before[i] + (at - before[i]) * 0.25);
                }
            })
        });
    });
}
