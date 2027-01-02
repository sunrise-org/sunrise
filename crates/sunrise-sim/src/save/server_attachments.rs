//! The server's own attachment map (`Holder::Server`), kept beside the world's other saved data.
use super::root::{RelPath, RootHandle, RootReadError};
use mod_api::{AttachmentError, Attachments, Holder};
use std::cell::OnceCell;
use sunrise_core::nbt::Tag;
use sunrise_mod_runtime::attachments::SharedCodecContext;

/// One attachment map for the whole world, `data/sunrise/server_attachments.dat`.
///
/// Bound where vanilla's `MinecraftServer` constructor makes its `SavedDataStorage`: before any
/// server hook, and until the world closes. The file is read at the first access, as
/// `SavedDataStorage.computeIfAbsent` does, so a world no mod asks costs no file work.
#[derive(Default)]
pub struct ServerAttachments {
    root: Option<RootHandle>,
    map: OnceCell<Attachments>,
}

impl ServerAttachments {
    /// Binds the map to the world at `root`; a map already bound to it is kept.
    pub fn open(&mut self, root: &RootHandle) {
        if !self.root.as_ref().is_some_and(|open| open.same_world(root)) {
            *self = Self {
                root: Some(root.clone()),
                map: OnceCell::new(),
            };
        }
    }

    /// Lets the world go; what was not saved is dropped.
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// The map, read from the world the first time. `MissingHolder` with no world bound, or while
    /// its file can't be read yet: an empty map would overwrite it at the next save.
    pub fn get(&self) -> Result<&Attachments, AttachmentError> {
        if let Some(map) = self.map.get() {
            return Ok(map);
        }
        let root = self.root.as_ref().ok_or(AttachmentError::MissingHolder)?;
        let map = load(root).map_err(|error| {
            log::warn!("the server's mod attachments were not read: {error}");
            AttachmentError::MissingHolder
        })?;
        Ok(self.map.get_or_init(|| map))
    }

    pub fn get_mut(&mut self) -> Result<&mut Attachments, AttachmentError> {
        self.get()?;
        self.map.get_mut().ok_or(AttachmentError::MissingHolder)
    }

    /// Writes the map with the world's other data; nothing if no one asked for it, or if it is
    /// empty and never had a file.
    pub fn save(&self, codec: &SharedCodecContext) {
        let (Some(root), Some(map)) = (&self.root, self.map.get()) else {
            return;
        };
        let data = map.to_nbt_for_save(codec.as_ref(), |owner, namespace, name, error| {
            mod_api::__private::report_attachment_save_error(
                Holder::Server,
                owner,
                namespace,
                name,
                error,
            );
        });
        let rel = rel("server_attachments.dat");
        if data.is_empty() && !root.exists(&rel) {
            return;
        }
        if let Err(error) = root.write_saved_data(&rel, Tag::Compound(data)) {
            log::warn!("the server's mod attachments were not written: {error}");
        }
    }
}

fn rel(name: &str) -> RelPath {
    RelPath::new(&format!("data/sunrise/{name}")).expect("a plain relative path")
}

/// An unreadable file is kept as `.dat.corrupt` and the map starts over, as a level's does.
fn load(root: &RootHandle) -> Result<Attachments, RootReadError> {
    let path = rel("server_attachments.dat");
    let why = match root.read_dat(&path) {
        Ok(None) => return Ok(Attachments::default()),
        Ok(Some(tag)) => match tag.get("data") {
            Some(Tag::Compound(data)) => return Ok(Attachments::from_nbt(data.clone())),
            _ => "no data compound".to_owned(),
        },
        Err(RootReadError::Unreadable { error, .. }) => error,
        Err(error) => return Err(error),
    };
    let aside = rel("server_attachments.dat.corrupt");
    log::warn!(
        "{path}: {why}; the server's mod attachments start over, the file is kept as {aside}"
    );
    if let Err(error) = root.set_aside(&path, &aside) {
        log::warn!("{path}: not moved aside: {error}");
    }
    Ok(Attachments::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_mod_runtime::attachments::{AttachmentCodec, AttachmentType};

    static COUNT: AttachmentType<i32> = AttachmentType {
        namespace: "server_test",
        name: "count",
        default: || 0,
        copy_on_death: false,
        sync_codec: None,
        codec: Some(AttachmentCodec {
            encode: |n: &i32, _| Ok(Some([("n".into(), Tag::Int(*n))].into())),
            decode: |c, _| match c.get(&"n".into()) {
                Some(Tag::Int(n)) => Ok(*n),
                _ => Err(AttachmentError::Decode),
            },
        }),
    };

    fn opened(root: &RootHandle) -> ServerAttachments {
        let mut store = ServerAttachments::default();
        store.open(root);
        store
    }

    #[test]
    fn no_file_is_touched_until_the_map_is_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let root = RootHandle::new(dir.path().to_path_buf());
        let file = dir.path().join("data/sunrise/server_attachments.dat");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"broken").unwrap();
        let mut store = opened(&root);
        store.save(&Default::default());
        assert_eq!(std::fs::read(&file).unwrap(), b"broken");

        assert_eq!(
            COUNT.get_existing(store.get_mut().unwrap(), Holder::Server),
            Ok(None)
        );
        let aside = file.with_extension("dat.corrupt");
        assert_eq!(std::fs::read(aside).unwrap(), b"broken");
        store.save(&Default::default());
        assert!(!file.exists(), "an empty map makes no file");
    }

    #[test]
    fn one_world_keeps_its_map_and_another_starts_from_its_own_file() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let first = RootHandle::new(first.path().to_path_buf());
        let second = RootHandle::new(second.path().to_path_buf());
        let mut store = opened(&first);
        COUNT
            .set(store.get_mut().unwrap(), Holder::Server, 7)
            .unwrap();
        store.open(&first);
        assert_eq!(
            COUNT.get_existing(store.get_mut().unwrap(), Holder::Server),
            Ok(Some(7))
        );
        store.save(&Default::default());
        store.open(&second);
        assert_eq!(
            COUNT.get_existing(store.get_mut().unwrap(), Holder::Server),
            Ok(None)
        );
        store.open(&first);
        assert_eq!(
            COUNT.get_existing(store.get_mut().unwrap(), Holder::Server),
            Ok(Some(7))
        );
        store.close();
        assert_eq!(store.get().err(), Some(AttachmentError::MissingHolder));
    }
}
