pub use sunrise_sim::benchmark::{
    SCENES, SEED, SWITCHES, Scenario, Setup, Switch, WORLD, parse_set,
};

/// Starts the run, driving the game through `driver`; the game quits when it is done, and the
/// report's path is printed.
pub fn start(driver: sunrise_sim::driver::Client, setup: Setup) {
    sunrise_sim::benchmark::start(driver, setup, crate::telemetry::keep_benchmark);
}
