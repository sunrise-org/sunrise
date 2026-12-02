/// The in-memory F2 frame (`ScreenshotEvent.getImage`), before either file is written.
///
/// RGBA8, top to bottom: `rgba.len()` is `width * height * 4`. Change the pixels, or
/// replace the whole image, and the normal PNG is what remains. A length other than
/// `width * height * 4` writes nothing and reports screenshot failure. The HDR copy
/// is not this image.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct ScreenshotImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row-major RGBA8.
    pub rgba: Vec<u8>,
}

impl ScreenshotImage {
    /// An RGBA8 frame of `width` by `height`.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
        }
    }
}

/// Where [`request_screenshot`](crate::prelude::ClientRenderClientHost::request_screenshot)
/// writes its PNG: an absolute file path, such as `/tmp/run/frame.png` or `C:\run\frame.png`.
///
/// [`new`](Self::new) checks only the path's shape. The request checks the file name as the
/// `screenshot` hook's is checked: no `\`, `:` or NUL, not ending in `.` or a space, not a
/// Windows device name such as `CON` or `NUL`, and the file is not a symbolic link. The
/// folders above it need not exist: the write makes them.
// no wire: a file path on this machine, never sent.
#[derive(Clone, Debug, PartialEq, Eq)]
// exhaustive: a private field; built only through `new`.
pub struct ScreenshotPath(std::path::PathBuf);

impl ScreenshotPath {
    /// `path`, or [`ScreenshotError::InvalidPath`] when it is relative or names no file (it ends
    /// in `..` or is a root). Touches no file.
    pub fn new(path: impl Into<std::path::PathBuf>) -> Result<Self, ScreenshotError> {
        let path = path.into();
        if !path.is_absolute() || path.file_name().is_none() || path.parent().is_none() {
            return Err(ScreenshotError::InvalidPath);
        }
        Ok(Self(path))
    }

    /// The path as given.
    pub fn as_path(&self) -> &std::path::Path {
        &self.0
    }
}

/// One capture asked for with
/// [`request_screenshot`](crate::prelude::ClientRenderClientHost::request_screenshot); the
/// `screenshot_taken` hook names it with its result. Each request gets a ticket no earlier
/// request of this client had.
// no wire: process-local handle to one capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
// exhaustive: only the engine creates tickets.
pub struct ScreenshotTicket(pub(crate) u64);

impl ScreenshotTicket {
    pub(crate) fn from_id(id: u64) -> Result<Self, &'static str> {
        if id == 0 {
            return Err("unpublished screenshot ticket");
        }
        Ok(Self(id))
    }
}

/// Why a capture was not taken or not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub enum ScreenshotError {
    /// Another capture owns the next frame or is still being written: an earlier request
    /// whose `screenshot_taken` has not fired, an agent control capture, an F2 screenshot or
    /// the world icon queued for this frame, or a running shader-pack screenshot sequence.
    /// Nothing was queued; ask again on a later frame.
    Busy,
    /// No frame is drawn here (a headless client), or the call came from inside a
    /// `screenshot_taken` listener. Nothing was queued.
    Unavailable,
    /// The path is relative or names no file, its file name breaks the
    /// [`ScreenshotPath`] rules, or the file is a symbolic link. Nothing was queued.
    InvalidPath,
    /// The frame could not be read back (it was lost with the graphics device, or with a
    /// renderer the game replaced before drawing it), or the PNG could not be written: a folder
    /// could not be made, the disk refused the file, or a symbolic link stood at the file (or at
    /// the `-hdr.png` copy an HDR frame also writes) when it was written. The game's log has the
    /// reason. The next request may follow at once.
    Failed,
}

impl std::fmt::Display for ScreenshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Busy => "another screenshot owns the next frame",
            Self::Unavailable => "no frame is drawn here",
            Self::InvalidPath => "the screenshot path is not an absolute file path it may write",
            Self::Failed => "the screenshot could not be read back or written",
        })
    }
}

impl std::error::Error for ScreenshotError {}

impl crate::NoBackend for ScreenshotError {
    fn no_backend() -> Self {
        Self::Unavailable
    }
}
