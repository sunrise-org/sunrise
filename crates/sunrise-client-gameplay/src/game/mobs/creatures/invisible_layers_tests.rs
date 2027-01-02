//! `LivingEntityRenderer.submit` leaves out only an invisible mob's body: each layer draws on,
//! but for those with an `isInvisible` check of their own.
use crate::game::client_side::native_client_session::tests::logged_client;
use crate::game::client_side::native_entity_refs::tests::with_client_game;
use crate::game::client_side::remote_client::tick::previous_tests::add_entity;
use sunrise_items::equipment::{CHEST, HEAD, MAINHAND};
use sunrise_items::items::ItemStack;
use sunrise_level::chunk::Chunk;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_protocol::packets::play::{self, Clientbound as C};
use sunrise_sim::mobs::Mob;

const ID: i32 = 94;

#[test]
#[ignore = "daily"]
fn an_invisible_mob_keeps_its_layers() {
    fn wear(m: &mut Mob) {
        for (slot, item) in [
            (HEAD, "iron_helmet"),
            (CHEST, "iron_chestplate"),
            (MAINHAND, "iron_sword"),
        ] {
            let item = ItemStack::new(&format!("minecraft:{item}"), 1);
            m.set_equipment_stack(slot, Some(item));
        }
    }
    // What to put on the mob, and whether it still draws when invisible.
    type Case = (&'static str, fn(&mut Mob), bool);
    let cases: [Case; 6] = [
        ("zombie", |_| (), false),
        // HumanoidArmorLayer and ItemInHandLayer.
        ("zombie", wear, true),
        // EyesLayer.
        ("spider", |_| (), true),
        // IronGolemFlowerLayer.
        ("iron_golem", |m| m.extra.counter = 400, true),
        // SheepWoolLayer: `isInvisible`.
        ("sheep", |_| (), false),
        // SnowGolemHeadLayer: `isInvisible`.
        ("snow_golem", |_| (), false),
    ];
    mod_platform::testing::with_mods(Default::default(), || {
        with_client_game(|game| {
            game.with_here(|game, lp| {
                let _server = logged_client(game, lp);
                let chunk = Chunk::empty(0, 0);
                game.client
                    .streaming
                    .insert_remote(&mut lp.common.lv.world, chunk);
                for (kind, dress, shown) in cases {
                    let key = add_entity(game, lp, ID, &format!("minecraft:{kind}"));
                    let mut draw = |dressed: bool, flags: i8| {
                        if dressed {
                            dress(lp.common.lv.bodies.mobs.get_mut(key).unwrap());
                        }
                        let values = vec![(0, serializer::BYTE, Value::Byte(flags))];
                        let data = play::SetEntityData { id: ID, values };
                        game.handle_packet(lp, C::SetEntityData(data)).unwrap();
                        game.prepare_entity_culling(lp);
                        let mut out = Vec::new();
                        game.mob_geometry(lp, glam::DVec3::new(2.5, 65.0, 8.5), 1.0, &mut out);
                        out.len()
                    };
                    let (bare, bare_hidden) = (draw(false, 0), draw(false, 0x20));
                    let (dressed, hidden) = (draw(true, 0), draw(true, 0x20));
                    assert!(hidden < dressed, "{kind}: the body hides");
                    assert_eq!(hidden > 0, shown, "{kind}: {hidden} of {dressed}");
                    assert_eq!(
                        hidden - bare_hidden,
                        dressed - bare,
                        "{kind}: all it was given shows"
                    );
                    let gone = play::RemoveEntities { ids: vec![ID] };
                    game.handle_packet(lp, C::RemoveEntities(gone)).unwrap();
                }
            })
        });
    });
}
