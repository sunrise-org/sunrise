#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatLineSource {
    Player,
    Server,
    Client,
}
