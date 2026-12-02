//! Dedicated server startup (`start_dedicated_game`) and server-side agent control socket setup.
use super::*;
use sunrise_gameplay_common::game::{
    integrated_link::ProfileResolverFactory, packs_common::cache_dir,
    resource_cpu_common::ServerCpuResources,
};
use sunrise_level::sim_settings::SimSettings;
use sunrise_sim::control;

/// The post-load setup for a dedicated server run: builds `ServerGame` with no window,
/// renderer, client reload, or audio device, runs `run_dedicated`, and shuts down.
#[allow(clippy::too_many_arguments)]
pub fn start_dedicated_game(
    res: &Arc<Resources>,
    pack: PackResources,
    options: Options,
    vanilla_root: std::path::PathBuf,
    mut settings: SimSettings,
    prepared: Option<ServerCpuResources>,
    services: dedicated::Services,
    profile_resolver: ProfileResolverFactory,
    ticket_activation: &'static mod_api::__private::game::TicketActivation,
) -> Result<()> {
    if options.benchmark.is_some() {
        // The run times the window's frames from its title screen: a dedicated server has
        // neither, so its run could only wait out the load limit.
        return Err("--benchmark measures the game window; a dedicated server has none".into());
    }
    if let Some(d) = options.distance_override {
        settings.render_distance = d;
    }
    let prepared = match prepared {
        Some(prepared) => Some(prepared),
        None => Some(ServerCpuResources::load(
            &sunrise_assets::resource_source::ResourceRoot::new(
                options.resources.clone(),
                cache_dir(),
                pack.source.clone(),
            ),
        )?),
    };
    let mut game =
        crate::game::ServerGame::new(res, pack, options, settings, prepared, profile_resolver)?;
    game.ui.vanilla_root = vanilla_root;
    game.server.ticket_activation = Some(ticket_activation);
    game.server.dedicated_services = Some(services);
    game.start_mods();
    game.refresh_loop_context()?;
    game.start_server_agent_control()?;
    let result = game.run_dedicated();
    game.native_game_shutting_down();
    result
}

impl crate::game::ServerGame<'_> {
    /// Open the server control socket according to the startup options and simulation settings.
    pub(in crate::game::server_side) fn start_server_agent_control(&mut self) -> Result<()> {
        if self.server.settings.no_ai {
            if self.common.options.control.is_some() {
                log::warn!(
                    "Sunrise: control socket not opened: {}",
                    sunrise_core::no_ai::REFUSAL
                );
            }
            return Ok(());
        }
        if let Some(path) = &self.common.options.control {
            let server = control::Server::start(path)
                .map_err(|e| format!("control socket {}: {e}", path.display()))?;
            log::info!("Sunrise: control socket {}", server.path().display());
            self.common.control = Some(server);
        } else if self.server.settings.agent_control {
            let path = control::default_path();
            match control::Server::start(&path) {
                Ok(server) => {
                    log::info!("Sunrise: control socket {}", server.path().display());
                    self.common.control = Some(server);
                }
                Err(e) => log::warn!("Sunrise: control socket {}: {e}", path.display()),
            }
        }
        Ok(())
    }
}

pub fn configure_launch_spans(on: bool) {
    tick_profile::want_spans(tick_profile::SPANS_SPIKES, on);
}

use sunrise_gameplay_common::game::mods::ModGameExt1 as _;
use sunrise_gameplay_common::game::native_hooks::game_shutting_down::GameHooks as _;
