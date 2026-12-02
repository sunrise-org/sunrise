//! Who caused an input event: a person at the keyboard (`user`), an agent (`agent`), or the
//! game itself (`game`, made-up input no one asked for). A person's input locks out a scripted
//! run's and owns the window's focus; an agent's never does.

/// Who caused an input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    /// The window's own events: someone at this computer's keyboard, mouse or pad.
    User,
    /// Input a mod injects for an agent, or the engine's Driver.
    Agent,
    /// Neither: input the game made up itself (pad menus, UI tasks).
    Game,
}
