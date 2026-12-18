//! The render crate's hook slots follow the mods: filled while an enabled mod listens,
//! cleared once it is switched off.
use crate::game::ClientGame;
use crate::game::native_entity_refs::tests::with_client_game;
use mod_api::{ClientParticleAddEvent, ClientParticleOptionsEvent, Flow, Hooks};
use sunrise_level::particle_options::{ParticleOptions, ParticleType};

struct Gust;
#[mod_api::__subscriptions]
impl Hooks for Gust {
    fn client_particle_add(&self, event: &mut ClientParticleAddEvent<'_>) -> Flow {
        event.pos[0] += 100.0;
        Flow::Continue
    }

    fn client_particle_options(&self, event: &mut ClientParticleOptionsEvent<'_>) {
        // The final position `client_particle_add` left, read-only here.
        assert_eq!(event.pos[0], 101.0);
        event.options.color = [f32::NAN, 0.0, 0.0, 1.0];
        event.options.to_color = [0.0, 1.0, 0.0];
        event.options.scale = 3.0;
    }
}

#[test]
#[ignore = "daily"]
fn particle_add_slot_follows_the_listening_mod() {
    mod_platform::testing::with_mods(
        vec![mod_api::ModEntry::new("gust", Box::new(Gust))].into(),
        || {
            with_client_game(|game| {
                let added_x = |game: &mut ClientGame<'_>| {
                    game.sync_render_hooks();
                    game.client.particles.0.requested = Some(Vec::new());
                    let smoke = ParticleOptions::simple(ParticleType::CampfireCosySmoke);
                    game.client
                        .particles
                        .0
                        .add(&smoke, [1.0, 2.0, 3.0], [0.0; 3]);
                    let requested = game.client.particles.0.requested.take().unwrap();
                    assert_eq!(requested.len(), 1);
                    (
                        requested[0].1[0],
                        requested[0].0.color,
                        requested[0].0.to_color,
                        requested[0].0.scale,
                    )
                };
                // A non-finite colour keeps the game's; the finite fields are taken.
                assert_eq!(added_x(game), (101.0, [1.0; 4], [0.0, 1.0, 0.0], 3.0));
                assert!(mod_api::__private::set_mod_enabled("gust", false));
                assert_eq!(added_x(game), (1.0, [1.0; 4], [1.0, 0.0, 0.0], 1.0));
                assert!(mod_api::__private::set_mod_enabled("gust", true));
                assert_eq!(added_x(game), (101.0, [1.0; 4], [0.0, 1.0, 0.0], 3.0));
            });
        },
    );
}
