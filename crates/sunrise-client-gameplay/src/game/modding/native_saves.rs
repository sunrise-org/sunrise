//! The `saves` host area: the saved worlds and servers of the game folder, through the helpers
//! the Select World, Edit World and Multiplayer screens use, and the deferred open and join
//! requests the client loop runs through the title screen's own actions.
use crate::game::PendingWorldEntry;
use crate::game::client_side::saving::ClientQuit;
use crate::game::toast_manager::SystemToastId;
use mod_api::{GameMode, NewWorldMode, OpenWorld, SavedServer, SavedWorld, SavedWorldError};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use sunrise_client::title::{self, Action, world_management};

/// The game folder's `saves/`, where the screens list worlds.
fn saves() -> Result<PathBuf, SavedWorldError> {
    std::env::current_dir()
        .map(|dir| dir.join("saves"))
        .map_err(|error| SavedWorldError::Io(error.to_string()))
}

/// `saves/<folder>` when `folder` is one plain folder name naming a directory there.
fn world_dir(saves: &Path, folder: &str) -> Option<PathBuf> {
    let mut parts = Path::new(folder).components();
    let (Some(std::path::Component::Normal(_)), None) = (parts.next(), parts.next()) else {
        return None;
    };
    let dir = saves.join(folder);
    std::fs::symlink_metadata(&dir)
        .is_ok_and(|meta| meta.is_dir())
        .then_some(dir)
}

impl crate::game::ClientGame<'_> {
    pub(in crate::game) fn saved_worlds(&self) -> Vec<SavedWorld> {
        let Ok(saves) = saves() else {
            return Vec::new();
        };
        title::list_worlds(&saves)
            .into_iter()
            .map(|world| {
                let last_played = world
                    .modified
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_millis() as u64);
                SavedWorld::new(
                    world.folder,
                    world.name,
                    last_played,
                    GameMode::from_id(world.game_mode).unwrap_or(GameMode::Survival),
                    world.hardcore,
                    world.commands,
                    world.version,
                )
            })
            .collect()
    }

    pub(in crate::game) fn world_folder(&self, folder: &str) -> Option<PathBuf> {
        world_dir(&saves().ok()?, folder)
    }

    pub(in crate::game) fn rename_world(
        &mut self,
        folder: &str,
        name: &str,
    ) -> Result<(), SavedWorldError> {
        let saves = self.editable_world(folder)?;
        if name.trim().is_empty() {
            return Err(SavedWorldError::InvalidName);
        }
        world_management::rename(&saves, folder, name)
            .map_err(|error| SavedWorldError::Io(error.to_string()))?;
        self.saves_changed();
        Ok(())
    }

    pub(in crate::game) fn backup_world(
        &mut self,
        folder: &str,
    ) -> Result<PathBuf, SavedWorldError> {
        let saves = self.editable_world(folder)?;
        let made = world_management::backup(&saves, folder).map_err(|error| error.to_string());
        let toast = title::backup_toast(
            folder,
            made.as_ref().map(|(_, bytes)| *bytes).map_err(Clone::clone),
        );
        self.add_system_toast(Some(SystemToastId::Title), toast);
        made.map(|(path, _)| path).map_err(SavedWorldError::Io)
    }

    pub(in crate::game) fn delete_world(&mut self, folder: &str) -> Result<(), SavedWorldError> {
        let saves = self.editable_world(folder)?;
        world_management::delete(&saves, folder)
            .map_err(|error| SavedWorldError::Io(error.to_string()))?;
        self.saves_changed();
        Ok(())
    }

    /// `SavesClientHost::logs_dir`: the game home's `logs/`, where `latest.log` is written.
    pub(in crate::game) fn logs_dir(&self) -> PathBuf {
        sunrise_level::logging::logs_dir(&sunrise_level::logging::game_home())
    }

    /// `SavesClientHost::crash_reports_dir`: the game home's `crash-reports/`.
    pub(in crate::game) fn crash_reports_dir(&self) -> PathBuf {
        sunrise_level::logging::crash_reports_dir(&sunrise_level::logging::game_home())
    }

    pub(in crate::game) fn saved_servers(&self) -> Vec<SavedServer> {
        let Ok(saves) = saves() else {
            return Vec::new();
        };
        sunrise_protocol::servers::load(&sunrise_client::multiplayer::servers_file(&saves))
            .into_iter()
            .map(|server| SavedServer::new(server.name, server.ip))
            .collect()
    }

    pub(in crate::game) fn request_open_world(&self, world: OpenWorld) -> bool {
        let action = match world {
            OpenWorld::Folder(folder) => {
                // The list's rows only: a folder without level data would open as a new world.
                let saved = saves().ok().and_then(|saves| world_dir(&saves, &folder));
                if !saved.is_some_and(|dir| {
                    dir.join("level.dat").is_file() || dir.join("level.dat_old").is_file()
                }) {
                    return false;
                }
                Action::Play { folder }
            }
            OpenWorld::New { name, seed, mode } => {
                let Some(title) = self.client.title.0.as_ref() else {
                    return false;
                };
                let (creative, hardcore) = match mode {
                    NewWorldMode::Survival => (false, false),
                    NewWorldMode::Hardcore => (false, true),
                    NewWorldMode::Creative => (true, false),
                    // `#[non_exhaustive]` in the mod API: a mode this engine has no Create World
                    // choice for is refused, as a request it can't run.
                    _ => return false,
                };
                title.new_world_action(&name, seed, creative, hardcore)
            }
            // `#[non_exhaustive]` in the mod API: a request kind this engine doesn't know is refused.
            _ => return false,
        };
        self.record_title_request(action)
    }

    pub(in crate::game) fn request_join_server(&self, address: &str) -> bool {
        let address = address.trim();
        if address.is_empty() {
            return false;
        }
        // Direct Connect's join: a fresh `ServerData`, not a saved row.
        self.record_title_request(Action::Connect {
            address: address.to_owned(),
            name: None,
            lan: false,
            realm: false,
        })
    }

    /// The client loop's half of `request_open_world` and `request_join_server`, after the hook:
    /// the title screen's own action, if the title screen is still up with nothing loading.
    pub(in crate::game::client_side) fn run_mod_title_request(
        &mut self,
    ) -> sunrise_game_data::Result<()> {
        let Some(action) = self.client.mod_title_request.take() else {
            return Ok(());
        };
        if !self.title_idle() {
            log::warn!("Sunrise: a mod's world request was dropped: the title screen closed first");
            return Ok(());
        }
        self.title_action(action)
    }

    /// Record a load for the client loop: only from an idle title screen, one at a time.
    fn record_title_request(&self, action: Action) -> bool {
        if !self.title_idle() || self.client.mod_title_request.borrow().is_some() {
            return false;
        }
        *self.client.mod_title_request.borrow_mut() = Some(action);
        true
    }

    /// The title screen is up, with no world or server loading and no quit pending.
    fn title_idle(&self) -> bool {
        self.client.title.0.is_some()
            && self.client.client_quit.get() == ClientQuit::Running
            && self.client.pending_save.0.is_none()
            && self.client.pending_entry.0.is_none()
            && self.client.integrated_starting.is_none()
            && self.client.integrated.is_none()
            && self.client.remote.is_none()
    }

    /// The saves folder, when the world in `folder` exists and is not open: not played, loading
    /// or about to load here, and not locked by another running copy.
    fn editable_world(&self, folder: &str) -> Result<PathBuf, SavedWorldError> {
        let saves = saves()?;
        let dir = world_dir(&saves, folder).ok_or(SavedWorldError::MissingFolder)?;
        let client = &self.client;
        let here = client
            .integrated
            .as_ref()
            .is_some_and(|server| server.save_folder == folder)
            || client
                .integrated_starting
                .as_ref()
                .is_some_and(|starting| starting.folder == folder)
            || matches!(&client.pending_entry.0,
                Some(PendingWorldEntry::Local { folder: pending, .. }) if pending == folder)
            || matches!(&*client.mod_title_request.borrow(),
                Some(Action::Play { folder: pending } | Action::Create { folder: pending, .. })
                    if pending == folder);
        if here || sunrise_sim::save::SessionLock::is_locked(&dir) {
            return Err(SavedWorldError::WorldOpen);
        }
        Ok(saves)
    }

    /// Saves changed behind the screens' back: the world list shows them again.
    fn saves_changed(&mut self) {
        if let Some(title) = self.client.title.0.as_mut() {
            title.worlds_changed();
        }
    }
}
