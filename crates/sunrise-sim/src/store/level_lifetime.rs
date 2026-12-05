use crate::fast_hash::FxHashMap;
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use sunrise_core::LevelKey;

/// One opened level's storage lifetime: a closed and a reopened level of one name never share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LevelInstance(NonZeroU64);

impl LevelInstance {
    /// The first instance a registry mints.
    pub const FIRST: Self = Self(NonZeroU64::MIN);

    pub const fn new(raw: u64) -> Option<Self> {
        match NonZeroU64::new(raw) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// The exact witness of a level: its dimension name and the storage lifetime that holds it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LevelLifetime {
    pub key: LevelKey,
    pub instance: LevelInstance,
}

/// Why a pin was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinMiss {
    /// The instance was open once and has been closed since.
    Retired,
    /// This registry never minted the instance.
    Unknown,
    /// The instance is open but under another dimension name.
    KeyMismatch { open: LevelKey },
}

impl fmt::Display for PinMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retired => f.write_str("the level instance is closed"),
            Self::Unknown => f.write_str("the level instance was never opened here"),
            Self::KeyMismatch { open } => {
                write!(
                    f,
                    "the level instance is open as {open}, not the pinned name"
                )
            }
        }
    }
}

impl std::error::Error for PinMiss {}

/// Why a close was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseRefused {
    /// Holds on the instance remain; none is released by the refusal.
    Busy { pins: u32 },
    /// The instance is not open.
    NotOpen,
}

impl fmt::Display for CloseRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy { pins } => write!(f, "the level instance is held by {pins} pins"),
            Self::NotOpen => f.write_str("the level instance is not open"),
        }
    }
}

impl std::error::Error for CloseRefused {}

#[derive(Debug)]
struct Life {
    lifetime: LevelLifetime,
    pins: AtomicU32,
}

/// A counted hold on one exact level instance; while any exists the instance cannot close.
#[derive(Debug)]
pub struct LevelPin {
    life: Arc<Life>,
}

impl LevelPin {
    fn take(life: &Arc<Life>) -> Self {
        life.pins.fetch_add(1, Ordering::AcqRel);
        Self {
            life: Arc::clone(life),
        }
    }

    pub fn lifetime(&self) -> LevelLifetime {
        self.life.lifetime
    }

    pub fn instance(&self) -> LevelInstance {
        self.life.lifetime.instance
    }

    pub fn key(&self) -> LevelKey {
        self.life.lifetime.key
    }
}

impl Clone for LevelPin {
    fn clone(&self) -> Self {
        Self::take(&self.life)
    }
}

impl Drop for LevelPin {
    fn drop(&mut self) {
        self.life.pins.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a journal or a transfer plan needs to hold an exact level instance, never a bare name.
pub trait LevelRegistryPin {
    /// Pins exactly `lifetime`: its instance must be open under that name.
    fn pin(&self, lifetime: LevelLifetime) -> Result<LevelPin, PinMiss>;
}

/// The open level instances of one server: the only source of `LevelInstance` values.
#[derive(Debug)]
pub struct LevelLives {
    next: u64,
    open: FxHashMap<LevelInstance, Arc<Life>>,
}

impl Default for LevelLives {
    fn default() -> Self {
        Self {
            next: LevelInstance::FIRST.get(),
            open: FxHashMap::default(),
        }
    }
}

impl LevelLives {
    /// Opens `key` as a fresh instance, distinct from every earlier one of the same name.
    pub fn open(&mut self, key: LevelKey) -> LevelLifetime {
        let instance = LevelInstance::new(self.next).expect("the instance counter starts at one");
        self.next = self
            .next
            .checked_add(1)
            .expect("a server opens fewer than u64::MAX levels");
        let lifetime = LevelLifetime { key, instance };
        self.open.insert(
            instance,
            Arc::new(Life {
                lifetime,
                pins: AtomicU32::new(0),
            }),
        );
        lifetime
    }

    /// The witness of an open instance.
    pub fn lifetime(&self, instance: LevelInstance) -> Option<LevelLifetime> {
        self.open.get(&instance).map(|life| life.lifetime)
    }

    pub fn is_open(&self, instance: LevelInstance) -> bool {
        self.open.contains_key(&instance)
    }

    /// Holds on `instance` right now.
    pub fn pins(&self, instance: LevelInstance) -> Option<u32> {
        self.open
            .get(&instance)
            .map(|life| life.pins.load(Ordering::Acquire))
    }

    /// Retires `instance` unless pinned; a refusal changes nothing.
    pub fn close(&mut self, instance: LevelInstance) -> Result<LevelLifetime, CloseRefused> {
        let life = self.open.get(&instance).ok_or(CloseRefused::NotOpen)?;
        let pins = life.pins.load(Ordering::Acquire);
        if pins != 0 {
            return Err(CloseRefused::Busy { pins });
        }
        let lifetime = life.lifetime;
        self.open.remove(&instance);
        Ok(lifetime)
    }
}

impl LevelRegistryPin for LevelLives {
    fn pin(&self, lifetime: LevelLifetime) -> Result<LevelPin, PinMiss> {
        match self.open.get(&lifetime.instance) {
            Some(life) if life.lifetime.key == lifetime.key => Ok(LevelPin::take(life)),
            Some(life) => Err(PinMiss::KeyMismatch {
                open: life.lifetime.key,
            }),
            None if lifetime.instance.get() < self.next => Err(PinMiss::Retired),
            None => Err(PinMiss::Unknown),
        }
    }
}
