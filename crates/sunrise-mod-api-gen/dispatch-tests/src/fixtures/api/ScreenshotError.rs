#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenshotError {
    Busy,
    Unavailable,
    InvalidPath,
    Failed,
}
