use std::sync::{Arc, Mutex, PoisonError};
use sunrise_game_data::Result;
use sunrise_sim::{lan::playerdata::Autosaves, save::SaveDir, save::SessionLock};

/// A world's lock taken before any session holds it: the saves it covers retire before the lock goes.
pub struct HeldLock {
    saves: Vec<Arc<SaveDir>>,
    lock: Option<SessionLock>,
}

impl HeldLock {
    pub fn new(lock: SessionLock) -> Self {
        Self {
            saves: Vec::new(),
            lock: Some(lock),
        }
    }

    /// A save directory opened under this lock, retired with it.
    pub fn hold(&mut self, save: &Arc<SaveDir>) {
        if !self.saves.iter().any(|known| Arc::ptr_eq(known, save)) {
            self.saves.push(save.clone());
        }
    }

    fn into_parts(mut self) -> (SessionLock, Vec<Arc<SaveDir>>) {
        let lock = self.lock.take().expect("a held lock is taken once");
        (lock, std::mem::take(&mut self.saves))
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        for save in std::mem::take(&mut self.saves) {
            if let Err(error) = save.retire() {
                log::error!("{error}");
            }
        }
        self.lock = None;
    }
}

/// An open world's lock, its save directories and player autosaves, all finished before the lock goes.
#[derive(Default)]
pub struct WorldSession {
    /// Before the lock: dropping the writer drains the player files while the world is locked.
    pub(in crate::game) autosaves: Autosaves,
    saves: Mutex<Vec<Arc<SaveDir>>>,
    lock: Option<SessionLock>,
}

impl WorldSession {
    /// Whether a world is open under this session's lock.
    pub fn locked(&self) -> bool {
        self.lock.is_some()
    }

    /// The world just prepared holds this lock; a lock already held goes after its saves retire.
    pub fn set_lock(&mut self, lock: SessionLock) {
        if self.lock.is_some()
            && let Err(error) = self.release()
        {
            log::error!("{error}");
        }
        self.lock = Some(lock);
    }

    /// Take over a prepared world's lock together with the saves it covers.
    pub(in crate::game) fn adopt(&mut self, held: HeldLock) {
        let (lock, saves) = held.into_parts();
        self.set_lock(lock);
        for save in &saves {
            self.register(save);
        }
    }

    /// Let the lock go with nothing retired, for a fixture that took one without opening a world.
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear_lock(&mut self) {
        self.lock = None;
    }

    /// A save directory the world opened: it is retired with the session.
    pub(in crate::game) fn register(&self, save: &Arc<SaveDir>) {
        let mut saves = self.saves.lock().unwrap_or_else(PoisonError::into_inner);
        if !saves.iter().any(|known| Arc::ptr_eq(known, save)) {
            saves.push(save.clone());
        }
    }

    /// Retire a save directory whose level closed for good, and take it out of the session.
    pub(in crate::game) fn retire_save(&self, save: &Arc<SaveDir>) -> Result<()> {
        self.saves
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|known| !Arc::ptr_eq(known, save));
        save.retire().map_err(Into::into)
    }

    /// Retire the saves in opening order, finish the player files, drop the lock; returns the first failure.
    pub fn release(&mut self) -> Result<()> {
        let mut first = None;
        let saves = std::mem::take(&mut *self.saves.lock().unwrap_or_else(PoisonError::into_inner));
        for save in saves {
            if let Err(error) = save.retire() {
                first.get_or_insert(error);
            }
        }
        self.autosaves.join_writer();
        self.lock = None;
        first.map_or(Ok(()), |error| Err(error.into()))
    }
}

impl Drop for WorldSession {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            log::error!("{error}");
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl crate::game::ServerGame<'_> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_world(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        request: super::world_loading::WorldRequest,
    ) -> Result<()> {
        let prepared = self.prepare_world_and_rules(request)?;
        self.finish_open_world(lp, prepared).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::nbt::Tag;
    use sunrise_level::chunk::LevelShape;
    use sunrise_sim::save::SaveClosed;

    fn entities(x: i32) -> Vec<((i32, i32), Vec<Tag>)> {
        vec![((x * 32, 0), vec![Tag::compound([("id", Tag::Int(x))])])]
    }

    fn save_in(dir: &std::path::Path) -> Arc<SaveDir> {
        Arc::new(SaveDir::new(dir.to_path_buf(), LevelShape::OVERWORLD, None))
    }

    #[test]
    fn stopping_with_a_cloned_save_lands_its_writes_before_the_lock_goes() {
        let dir = tempfile::tempdir().unwrap();
        let save = save_in(dir.path());
        let kept = save.clone();
        let mut session = WorldSession::default();
        session.set_lock(SessionLock::acquire(dir.path()).unwrap());
        session.register(&save);
        drop(save);
        for x in 0..4 {
            kept.save_entities_later(entities(x)).unwrap();
        }

        assert!(SessionLock::acquire(dir.path()).is_err());
        session.release().unwrap();

        let lock = SessionLock::acquire(dir.path()).expect("the world is free once released");
        let error = kept.save_entities_later(entities(9)).unwrap_err();
        assert!(error.downcast_ref::<SaveClosed>().is_some());
        let disk = save_in(dir.path());
        for x in 0..4 {
            assert_eq!(disk.load_entities(x * 32, 0).unwrap().len(), 1);
        }
        assert!(disk.load_entities(9 * 32, 0).unwrap().is_empty());
        drop(lock);
    }

    fn listing(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
        let mut out = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    pending.push(entry.path());
                } else {
                    out.push((entry.path(), meta.len(), meta.modified().unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn reads_through_a_kept_save_after_the_lock_goes_evict_and_change_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let save = save_in(dir.path());
        let mut session = WorldSession::default();
        session.set_lock(SessionLock::acquire(dir.path()).unwrap());
        session.register(&save);
        for x in 0..4 {
            save.save_entities_later(entities(x)).unwrap();
        }
        session.release().unwrap();

        let lock = SessionLock::acquire(dir.path()).expect("the world is free once released");
        let before = listing(dir.path());
        for x in 0..300 {
            save.load_entities(x * 32, 0).unwrap();
        }

        assert_eq!(listing(dir.path()), before);
        drop(lock);
    }

    #[test]
    fn a_dropped_held_lock_retires_a_save_a_live_locator_still_holds_before_the_lock_goes() {
        let dir = tempfile::tempdir().unwrap();
        let save = save_in(dir.path());
        let locator = save.clone();
        let mut held = HeldLock::new(SessionLock::acquire(dir.path()).unwrap());
        held.hold(&save);
        drop(save);
        for x in 0..4 {
            locator.save_entities_later(entities(x)).unwrap();
        }

        assert!(SessionLock::acquire(dir.path()).is_err());
        drop(held);

        let lock = SessionLock::acquire(dir.path()).expect("the world is free once dropped");
        let error = locator.save_entities_later(entities(9)).unwrap_err();
        assert!(error.downcast_ref::<SaveClosed>().is_some());
        let disk = save_in(dir.path());
        for x in 0..4 {
            assert_eq!(disk.load_entities(x * 32, 0).unwrap().len(), 1);
        }
        drop(lock);
    }

    #[test]
    fn an_adopted_held_lock_keeps_its_save_open_until_the_session_releases() {
        let dir = tempfile::tempdir().unwrap();
        let save = save_in(dir.path());
        let mut held = HeldLock::new(SessionLock::acquire(dir.path()).unwrap());
        held.hold(&save);
        let mut session = WorldSession::default();

        session.adopt(held);

        assert!(session.locked());
        save.save_entities_later(entities(1)).unwrap();
        assert!(SessionLock::acquire(dir.path()).is_err());
        session.release().unwrap();
        assert!(save.save_entities_later(entities(2)).is_err());
        assert!(SessionLock::acquire(dir.path()).is_ok());
    }

    #[test]
    fn replacing_a_live_lock_retires_the_saves_it_covered_first() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let save = save_in(first.path());
        let mut session = WorldSession::default();
        session.set_lock(SessionLock::acquire(first.path()).unwrap());
        session.register(&save);
        save.save_entities_later(entities(1)).unwrap();

        session.set_lock(SessionLock::acquire(second.path()).unwrap());

        let error = save.save_entities_later(entities(2)).unwrap_err();
        assert!(error.downcast_ref::<SaveClosed>().is_some());
        assert!(SessionLock::acquire(first.path()).is_ok());
        assert!(SessionLock::acquire(second.path()).is_err());
        assert!(session.locked());
    }

    #[test]
    fn a_save_that_fails_to_retire_is_reported_and_the_lock_still_goes() {
        let dir = tempfile::tempdir().unwrap();
        let save = save_in(dir.path());
        let mut session = WorldSession::default();
        session.set_lock(SessionLock::acquire(dir.path()).unwrap());
        session.register(&save);
        save.save_entities_later(entities(1)).unwrap();
        save.inject_retire_error_for_test(std::io::Error::other("disk gone"));

        let error = session.release().unwrap_err();

        assert!(error.to_string().contains("disk gone"));
        assert!(!session.locked());
        assert!(SessionLock::acquire(dir.path()).is_ok());
    }
}
