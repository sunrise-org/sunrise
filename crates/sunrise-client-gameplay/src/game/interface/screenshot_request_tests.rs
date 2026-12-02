//! `ClientRenderClientHost::request_screenshot` through a real offscreen frame: the next frame is
//! read back and written as a PNG at the mod's path, `screenshot_taken` reports it with the
//! request's ticket, and F2's `screenshot` hook does not fire. The game and the mod table are
//! process-wide, so the case runs in a process of its own.
use crate::game::native_entity_refs::tests::{run_fresh_cases, with_client_game};
use crate::game::native_hooks::particle_count_tests::frame_scene;
use mod_api::{
    ClientHost, Flow, Hooks, ModEntry, ScreenshotError, ScreenshotEvent, ScreenshotPath,
    ScreenshotTakenEvent, ScreenshotTicket,
};
use mod_platform::testing::with_mods;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NAME: &str = "game::client_side::screenshot_request_tests::a_requested_screenshot_is_written_and_reported_with_its_ticket";
const CASE: &str = "SUNRISE_SCREENSHOT_REQUEST_CASE";

type Taken = (
    ScreenshotTicket,
    Result<[u32; 2], ScreenshotError>,
    Result<ScreenshotTicket, ScreenshotError>,
);

#[derive(Default)]
struct Heard {
    /// Each `screenshot_taken`: its ticket, its result and what a request from inside it got.
    taken: Vec<Taken>,
    /// F2's hook.
    f2: u32,
}

struct Probe {
    heard: Arc<Mutex<Heard>>,
    again: ScreenshotPath,
}

#[mod_api::__subscriptions]
impl Hooks for Probe {
    fn screenshot_taken(&self, host: &mut dyn ClientHost, event: &mut ScreenshotTakenEvent) {
        let nested = host.request_screenshot(self.again.clone());
        self.heard
            .lock()
            .unwrap()
            .taken
            .push((event.ticket, event.result, nested));
    }

    fn screenshot(&self, _: &mut dyn ClientHost, _: &mut ScreenshotEvent) -> Flow {
        self.heard.lock().unwrap().f2 += 1;
        Flow::Continue
    }
}

/// A headless client refuses; with a frame, the request is written once at its window's size,
/// a second request while it is pending is `Busy`, one from inside the hook is `Unavailable`,
/// and a device name is `InvalidPath`.
#[test]
#[ignore = "daily"]
fn a_requested_screenshot_is_written_and_reported_with_its_ticket() {
    if run_fresh_cases(NAME, CASE, &["frame"]) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // The folder does not exist yet: the write makes it.
    let file = dir.path().join("shots").join("frame.png");
    let path = |p: &std::path::Path| ScreenshotPath::new(p).unwrap();
    let heard = Arc::new(Mutex::new(Heard::default()));
    let mods = vec![ModEntry::new(
        "screenshot_probe",
        Box::new(Probe {
            heard: heard.clone(),
            again: path(&dir.path().join("again.png")),
        }),
    )];
    assert_eq!(
        ScreenshotPath::new("frame.png"),
        Err(ScreenshotError::InvalidPath)
    );
    with_client_game(|game| {
        with_mods(mods.into(), || {
            assert_eq!(
                game.request_screenshot(path(&file)),
                Err(ScreenshotError::Unavailable)
            );
            let _event_loop = frame_scene(game);
            game.client.screen = super::Screen::Playing;
            assert_eq!(
                game.request_screenshot(path(&dir.path().join("CON"))),
                Err(ScreenshotError::InvalidPath)
            );
            let ticket = game.request_screenshot(path(&file)).unwrap();
            assert_eq!(
                game.request_screenshot(path(&dir.path().join("second.png"))),
                Err(ScreenshotError::Busy)
            );
            assert!(game.render().unwrap());
            // The frame is read back; its PNG is being written on a worker.
            game.finish_frame_screenshots();
            assert_eq!(
                game.request_screenshot(path(&dir.path().join("second.png"))),
                Err(ScreenshotError::Busy)
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            while heard.lock().unwrap().taken.is_empty() {
                assert!(Instant::now() < deadline, "screenshot_taken never fired");
                std::thread::sleep(Duration::from_millis(10));
                game.finish_frame_screenshots();
            }
            let panics = mod_api::__private::take_hook_panics();
            assert!(panics.is_empty(), "{panics:?}");
            let got = heard.lock().unwrap();
            assert_eq!(
                got.taken,
                [(ticket, Ok([320, 240]), Err(ScreenshotError::Unavailable))]
            );
            assert_eq!(got.f2, 0);
            drop(got);
            let png =
                png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&file).unwrap()))
                    .read_info()
                    .unwrap();
            assert_eq!((png.info().width, png.info().height), (320, 240));
            assert!(!dir.path().join("again.png").exists());
            assert!(!dir.path().join("second.png").exists());
            // The hook has returned: the next request is taken, with a new ticket.
            let next = game
                .request_screenshot(path(&dir.path().join("next.png")))
                .unwrap();
            assert_ne!(next, ticket);
            // The renderer is rebuilt before drawing it, as a device recovery or a renderer
            // setting does: the queued frame is gone, the request hears `Failed` once the frame
            // ends, and the slot is free for the next one.
            let window = game.client.renderer.0.as_ref().unwrap().window().clone();
            drop(game.client.renderer.0.take());
            let renderer = game.new_renderer(window).unwrap();
            game.set_renderer(renderer);
            game.finish_frame_screenshots();
            let got = heard.lock().unwrap();
            assert_eq!(
                got.taken[1..],
                [(
                    next,
                    Err(ScreenshotError::Failed),
                    Err(ScreenshotError::Unavailable)
                )]
            );
            drop(got);
            assert!(!dir.path().join("next.png").exists());
            let last = game
                .request_screenshot(path(&dir.path().join("last.png")))
                .unwrap();
            assert_ne!(last, next);
        });
    });
}
