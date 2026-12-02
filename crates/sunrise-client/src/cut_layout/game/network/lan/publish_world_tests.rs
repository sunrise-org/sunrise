//! A client mod's `publish_world`, through a real integrated world and its server thread.
use crate::game::server_side::native_entity_refs::tests::with_client_game;
use mod_api::{ClientHost, GameMode, PublishError, PublishSettings, ServerHost};
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};
use sunrise_gameplay::game::server_side::integrated::test_owner_request;
use sunrise_gameplay_common::game::test_fixtures::run_fresh_cases;
use sunrise_sim::{save::WorldPreset, world_options::WorldOptions};

const NAME: &str = "cut_layout::game::client_side::lan_client::publish_world_tests::a_mod_publishes_its_own_world_once";

/// Refused with no world of its own; then it opens the world on the port asked for, with
/// the asked default game mode and guest commands, as the server sees it, and `published_port`
/// reads that port; a second call is refused while it stays open.
#[test]
#[ignore = "daily"]
fn a_mod_publishes_its_own_world_once() {
    if run_fresh_cases(NAME, "SUNRISE_PUBLISH_WORLD_CHILD", &["publish"]) {
        return;
    }
    with_client_game(|game| {
        let host: &mut dyn ClientHost = game;
        assert_eq!(
            host.publish_world(PublishSettings::default()),
            Err(PublishError::NotIntegrated)
        );
        assert_eq!(host.published_port(), None);
        game.client.settings.render_distance = 2;
        game.client.settings.simulation_distance = 2;
        let options = WorldOptions {
            world_type: WorldPreset::Flat,
            ..Default::default()
        };
        game.open_integrated(
            "publish_world",
            Some("Publish world"),
            Some(1),
            true,
            Some(&options),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !game
            .client
            .remote
            .as_ref()
            .is_some_and(|r| r.logged_in && r.joined)
        {
            game.poll_remote().unwrap();
            assert!(Instant::now() < deadline, "integrated play not ready");
            std::thread::yield_now();
        }

        let host: &dyn ClientHost = game;
        assert_eq!(host.published_port(), None, "not published yet");
        let port = sunrise_sim::lan::available_port();
        let mut settings = PublishSettings::default();
        settings.game_mode = Some(GameMode::Adventure);
        settings.cheats = true;
        settings.port = Some(port);
        let host: &mut dyn ClientHost = game;
        assert_eq!(host.publish_world(settings), Ok(port));
        assert_eq!(host.published_port(), Some(port));
        assert_eq!(
            host.publish_world(PublishSettings::default()),
            Err(PublishError::AlreadyPublished)
        );

        let (answer, seen) = sync_channel(1);
        let sent = game
            .client
            .integrated
            .as_ref()
            .unwrap()
            .tasks
            .send(test_owner_request(move |server, _| {
                let host: &dyn ServerHost = server;
                let published = host.server_is_published();
                let guest_commands = server
                    .server
                    .lan
                    .as_ref()
                    .unwrap()
                    .hub
                    .config
                    .guest_commands;
                let _ = answer.send((
                    published,
                    server.published_port(),
                    server.level.mode(),
                    guest_commands,
                ));
            }));
        assert!(sent.is_ok(), "send the server-side read");
        let seen = seen
            .recv_timeout(Duration::from_secs(30))
            .expect("the server thread answered");
        assert_eq!(seen, (true, Some(port), 2, true));
        game.leave_server(None).unwrap();
    });
}
