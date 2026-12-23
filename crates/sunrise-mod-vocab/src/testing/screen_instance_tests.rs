//! Screen instance identity through the fake host.
use crate::prelude::ScreensClientHost;
use crate::testing::FakeHost;

#[test]
fn fake_host_screen_instance_mints_stable_distinct_and_invalidates() {
    let mut host = FakeHost::new();
    assert_eq!(host.current_screen_instance(), None);
    let first = host.open_screen_instance();
    assert_eq!(host.current_screen_instance(), Some(first));
    assert_eq!(host.current_screen_instance(), Some(first));
    host.close_screen_instance();
    assert_eq!(host.current_screen_instance(), None);
    let second = host.open_screen_instance();
    assert!(host.current_screen_instance().is_some());
    assert_ne!(second, first);
    let third = host.open_screen_instance();
    assert!(host.current_screen_instance().is_some());
    assert_ne!(third, second);
}
