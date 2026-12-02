//! The saved worlds and the multiplayer server list on the client's game folder, as the
//! Select World, Edit World and Multiplayer screens show them.
use crate::GameMode;

/// One saved world as the Select World list shows it (`LevelSummary`), read with
/// [`saved_worlds`](crate::prelude::SavesClientHost::saved_worlds).
// no wire: a process-local read of the game folder
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SavedWorld {
    /// The world's folder in `saves/` (`LevelSummary.getLevelId`): the key every other saves
    /// method takes. Renaming the world leaves it unchanged.
    pub folder: String,
    /// The world's name (`level.dat`'s `LevelName`); the folder name for a world whose
    /// `level.dat` does not read.
    pub name: String,
    /// When the world was last played, in milliseconds since the Unix epoch
    /// (`LevelSummary.getLastPlayed`): `level.dat`'s `LastPlayed`, else the file's modification
    /// time.
    pub last_played: u64,
    /// The saved game mode (`LevelSummary.getGameMode`).
    pub mode: GameMode,
    /// A hardcore world (`LevelSummary.isHardcore`).
    pub hardcore: bool,
    /// Commands are allowed (`LevelSummary.hasCommands`).
    pub cheats: bool,
    /// The name of the game version that last saved the world (`LevelSummary.getWorldVersionName`).
    pub version: String,
}

impl SavedWorld {
    /// A world row from its parts.
    pub fn new(
        folder: String,
        name: String,
        last_played: u64,
        mode: GameMode,
        hardcore: bool,
        cheats: bool,
        version: String,
    ) -> Self {
        Self {
            folder,
            name,
            last_played,
            mode,
            hardcore,
            cheats,
            version,
        }
    }
}

/// One row of the multiplayer server list (`ServerData`), read with
/// [`saved_servers`](crate::prelude::SavesClientHost::saved_servers).
// no wire: a process-local read of the game folder
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SavedServer {
    /// The name the player gave the server (`ServerData.name`).
    pub name: String,
    /// The address as saved (`ServerData.ip`), with any port.
    pub address: String,
}

impl SavedServer {
    /// A server row from its parts.
    pub fn new(name: String, address: String) -> Self {
        Self { name, address }
    }
}

/// The game mode Create New World offers (`WorldCreationUiState.SelectedGameMode`).
// no wire: an argument of a process-local client request
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NewWorldMode {
    /// Survival.
    Survival,
    /// Survival locked to Hard, one life, no commands and no bonus chest.
    Hardcore,
    /// Creative.
    Creative,
}

/// What [`request_open_world`](crate::prelude::SavesClientHost::request_open_world) opens.
// no wire: an argument of a process-local client request
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenWorld {
    /// The saved world in this folder of `saves/`, as Play Selected World opens it.
    Folder(String),
    /// A new world, as Create New World makes it with every other option at its default.
    New {
        /// The world's name; its folder is derived from it as the screen derives it
        /// (`FileUtil.findAvailableName`).
        name: String,
        /// The seed; `None` picks a random one, as an empty seed field does.
        seed: Option<i64>,
        /// The game mode.
        mode: NewWorldMode,
    },
}

/// Why a saves method changed nothing.
// no wire: refusal of a process-local client operation
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SavedWorldError {
    /// The world is open: played, loading or about to load in this game, or locked by another
    /// running copy (`LevelSummary.isLocked`).
    WorldOpen,
    /// `saves/` has no world folder of that name, or the name is not a single folder name.
    MissingFolder,
    /// The new name is blank, which Edit World's Save refuses.
    InvalidName,
    /// The disk refused; the text is the system's own error.
    Io(String),
}

impl std::fmt::Display for SavedWorldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorldOpen => f.write_str("the world is open"),
            Self::MissingFolder => f.write_str("there is no world in that folder"),
            Self::InvalidName => f.write_str("the world name is blank"),
            Self::Io(error) => write!(f, "the world could not be changed: {error}"),
        }
    }
}

impl std::error::Error for SavedWorldError {}
