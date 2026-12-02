//! The saved worlds and servers of the client's game folder, and loading one of them.
use crate::*;
/// The client host's methods of the `saves` area, implemented by the game and reached through [`crate::ClientHost`].
#[sunrise_mod_api_macros::host_area]
pub trait SavesClientHost {
    /// Side: client.
    /// The saved worlds in `saves/`, newest first, as the Select World list shows them
    /// (`LevelStorageSource.loadLevelSummaries`, sorted as `WorldSelectionList` sorts them). A
    /// world whose `level.dat` does not read is still listed, named after its folder. Reads every
    /// world's `level.dat` on the calling thread: call it when the list is wanted, not per frame.
    fn saved_worlds(&self) -> Vec<SavedWorld>;
    /// Side: client.
    /// The full path of the world in `_folder` of `saves/` (`LevelStorageAccess.getLevelDirectory`),
    /// or `None` when `_folder` is not a single folder name or names no folder there.
    fn world_folder(&self, _folder: &str) -> Option<std::path::PathBuf>;
    /// Side: client.
    /// Renames the world in `_folder` to `_name`, trimmed, as Edit World's Save does
    /// (`LevelStorageAccess.renameLevel`): only `level.dat`'s `LevelName` changes, never the
    /// folder. Returns [`SavedWorldError::WorldOpen`] while that world is open,
    /// [`SavedWorldError::MissingFolder`] for an unknown folder, [`SavedWorldError::InvalidName`]
    /// for a blank name and [`SavedWorldError::Io`] when `level.dat` does not read or write.
    fn rename_world(&mut self, _folder: &str, _name: &str) -> Result<(), SavedWorldError>;
    /// Side: client.
    /// Zips the world in `_folder` into the game folder's `backups/` and returns the zip's path, as
    /// Edit World's Make Backup does (`EditWorldScreen.makeBackupAndShowToast`), with the same
    /// success or failure toast. The zip is written on the calling thread, which waits as long as a
    /// big world takes. Returns [`SavedWorldError::WorldOpen`] while that world is open,
    /// [`SavedWorldError::MissingFolder`] for an unknown folder and [`SavedWorldError::Io`] when
    /// the zip cannot be written; a failed zip is removed.
    fn backup_world(&mut self, _folder: &str) -> Result<std::path::PathBuf, SavedWorldError>;
    /// Side: client.
    /// Deletes the world in `_folder` for good, as Select World's Delete does
    /// (`LevelStorageAccess.deleteLevel`): the world's lock is taken first, symbolic links inside
    /// are removed and never followed, and a failed pass is retried up to five times half a second
    /// apart on the calling thread. Ask the player first: nothing can bring the world back.
    /// Returns [`SavedWorldError::WorldOpen`] while that world is open,
    /// [`SavedWorldError::MissingFolder`] for an unknown folder and [`SavedWorldError::Io`] when
    /// the files cannot be removed.
    fn delete_world(&mut self, _folder: &str) -> Result<(), SavedWorldError>;
    /// Side: client.
    /// The multiplayer server list (`ServerList.load`): the rows `servers.dat` shows, in its
    /// order, without the hidden ones. Empty when the file is missing or does not read.
    fn saved_servers(&self) -> Vec<SavedServer>;
    /// Side: client.
    /// Asks the client to open `_world` from the title screen after the calling hook returns, through
    /// the screens' own load path (`WorldOpenFlows.openWorld`, or `createFreshLevel` for
    /// [`OpenWorld::New`]): a saved world that needs recovery, or was saved with mods that are not
    /// loaded, asks the player first as it does from the list. Returns `true` if the request was
    /// recorded, not if the world opened; `false` for an [`OpenWorld::Folder`] with no saved world
    /// in it, outside the title screen (a world is open or joining), while a quit is pending, or
    /// when a world load or server join is already pending.
    #[decline_unavailable]
    fn request_open_world(&self, _world: OpenWorld) -> bool;
    /// Side: client.
    /// Asks the client to join the server at `_address` from the title screen after the calling hook
    /// returns, as Direct Connect does (`ConnectScreen.startConnecting`); a failed join shows the
    /// screen's own error. Returns `true` if the request was recorded, not if the join succeeded;
    /// `false` for a blank address, outside the title screen (a world is open or joining), while a
    /// quit is pending, or when a world load or server join is already pending.
    #[decline_unavailable]
    fn request_join_server(&self, _address: &str) -> bool;
    /// Side: client.
    /// The folder the game writes its logs in, `latest.log` and the dated archives
    /// (`logs/` of the game home: `--home`, else `SUNRISE_HOME`, else `sunrise` in the platform
    /// data folder). It is the game home's, not the instance's game folder that `saves/` is in.
    /// It may not exist yet. Cost: one path built.
    fn logs_dir(&self) -> std::path::PathBuf;
    /// Side: client.
    /// The folder the game writes its crash reports in (`crash-reports/` of the game home, as
    /// for [`Self::logs_dir`]). It may not exist yet. Cost: one path built.
    fn crash_reports_dir(&self) -> std::path::PathBuf;
}
