//! Known native data components and the client wire-ID table. Installed once before networking.
use super::{Component, Stack, Template, component};
use crate::buf::{Codec, Reader};
use std::sync::OnceLock;
use sunrise_core::nbt::Tag;

struct Types {
    first: i32,
    /// Client-synced names, sorted. Index plus `first` is the wire id.
    names: Vec<String>,
    /// Server-only names, sorted. Known on the server, never assigned a wire id.
    server_only: Vec<String>,
}

static TYPES: OnceLock<Types> = OnceLock::new();

#[derive(Debug, PartialEq, Eq)]
pub enum InstallError {
    InvalidRange,
    DuplicateName,
    InvalidName,
    AlreadyInstalled,
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidRange => "invalid component ID range",
            Self::DuplicateName => "duplicate component name",
            Self::InvalidName => "invalid component name",
            Self::AlreadyInstalled => "component types already installed",
        })
    }
}
impl std::error::Error for InstallError {}

fn namespaced(name: &str) -> bool {
    sunrise_core::identifier::Identifier::parse_namespaced(name).is_some()
}

fn sorted_unique(mut names: Vec<String>) -> Result<Vec<String>, InstallError> {
    if names.iter().any(|name| !namespaced(name)) {
        return Err(InstallError::InvalidName);
    }
    names.sort();
    if names.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(InstallError::DuplicateName);
    }
    Ok(names)
}

/// Install sorted client-synced names after the built-in component IDs, plus
/// server-only names that stay in the known registry without a wire id.
/// This is an internal transport seam, not a native-mod API.
#[doc(hidden)]
pub fn install(
    first: i32,
    names: Vec<String>,
    server_only: Vec<String>,
) -> Result<(), InstallError> {
    if first < 0
        || i32::try_from(names.len())
            .ok()
            .and_then(|n| first.checked_add(n))
            .is_none()
    {
        return Err(InstallError::InvalidRange);
    }
    let names = sorted_unique(names)?;
    let server_only = sorted_unique(server_only)?;
    if names
        .iter()
        .any(|name| server_only.binary_search(name).is_ok())
    {
        return Err(InstallError::DuplicateName);
    }
    TYPES
        .set(Types {
            first,
            names,
            server_only,
        })
        .map_err(|_| InstallError::AlreadyInstalled)
}

pub(crate) fn contains(id: i32) -> bool {
    name(id).is_some()
}

/// Check a decoded stack before converting it on an unverified connection.
#[doc(hidden)]
pub fn permitted(stack: &Stack, negotiated: bool) -> crate::Result<bool> {
    permitted_with_names(stack, negotiated, &super::NoNames)
}

#[doc(hidden)]
pub fn permitted_with_names(
    stack: &Stack,
    negotiated: bool,
    names: &dyn super::Names,
) -> crate::Result<bool> {
    if negotiated || entries().next().is_none() {
        return Ok(true);
    }
    fn contains_custom(stack: &Stack, names: &dyn super::Names) -> crate::Result<bool> {
        if stack.removed.iter().any(|id| contains(*id)) {
            return Ok(true);
        }
        for (id, value) in &stack.added {
            if contains(*id) {
                return Ok(true);
            }
            match value {
                Component::Stacks(stacks) => {
                    for stack in stacks {
                        if contains_custom(stack, names)? {
                            return Ok(true);
                        }
                    }
                }
                Component::TooltipDisplay { hidden, .. }
                    if hidden.iter().any(|id| contains(*id)) =>
                {
                    return Ok(true);
                }
                Component::Raw(bytes)
                    if matches!(
                        *id,
                        component::USE_REMAINDER
                            | component::POT_DECORATIONS
                            | component::CONTAINER
                            | component::SULFUR_CUBE_CONTENT
                    ) =>
                {
                    let mut reader = Reader::new(bytes).with_names(names);
                    let count = match *id {
                        component::USE_REMAINDER | component::SULFUR_CUBE_CONTENT => 1,
                        component::POT_DECORATIONS => 4,
                        _ => reader.count(256)?,
                    };
                    for _ in 0..count {
                        if (matches!(
                            *id,
                            component::USE_REMAINDER | component::SULFUR_CUBE_CONTENT
                        ) || reader.bool()?)
                            && contains_custom(&Template::read(&mut reader)?, names)?
                        {
                            return Ok(true);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    }
    Ok(!contains_custom(stack, names)?)
}

#[doc(hidden)]
pub fn name(id: i32) -> Option<&'static str> {
    let types = TYPES.get()?;
    let index = usize::try_from(id.checked_sub(types.first)?).ok()?;
    types.names.get(index).map(String::as_str)
}

#[doc(hidden)]
pub fn id(name: &str) -> Option<i32> {
    let types = TYPES.get()?;
    let index = types
        .names
        .binary_search_by(|n| n.as_str().cmp(name))
        .ok()?;
    types.first.checked_add(i32::try_from(index).ok()?)
}

#[doc(hidden)]
pub fn entries() -> impl Iterator<Item = (i32, &'static str)> {
    TYPES.get().into_iter().flat_map(|types| {
        types.names.iter().enumerate().filter_map(|(index, name)| {
            Some((
                types.first.checked_add(i32::try_from(index).ok()?)?,
                name.as_str(),
            ))
        })
    })
}

/// Whether `name` is a registered native component of either sync audience.
#[doc(hidden)]
pub fn known(name: &str) -> bool {
    id(name).is_some() || is_server_only(name)
}

/// Whether `name` is a registered server-only native component.
#[doc(hidden)]
pub fn is_server_only(name: &str) -> bool {
    TYPES.get().is_some_and(|types| {
        types
            .server_only
            .binary_search_by(|n| n.as_str().cmp(name))
            .is_ok()
    })
}

/// Every known native component name, client-synced and server-only.
#[doc(hidden)]
pub fn known_entries() -> impl Iterator<Item = &'static str> {
    TYPES.get().into_iter().flat_map(|types| {
        types
            .names
            .iter()
            .chain(types.server_only.iter())
            .map(String::as_str)
    })
}

/// Registered server-only native component names.
#[doc(hidden)]
pub fn server_only_entries() -> impl Iterator<Item = &'static str> {
    TYPES
        .get()
        .into_iter()
        .flat_map(|types| types.server_only.iter().map(String::as_str))
}

/// Whether any server-only native component type is registered.
#[doc(hidden)]
pub fn has_server_only() -> bool {
    TYPES
        .get()
        .is_some_and(|types| !types.server_only.is_empty())
}

fn patch_component_name(key: &sunrise_core::nbt::JavaString) -> String {
    let text = key.to_string_lossy();
    text.strip_prefix('!').unwrap_or(&text).to_owned()
}

/// Drop server-only entries from a component patch, including nested stack
/// templates (`components` compounds) that encode_components writes for
/// bundles, containers, charged projectiles, pot decorations and remainders.
#[doc(hidden)]
pub fn redact_server_only_patch(tag: &mut Tag) {
    if !has_server_only() {
        return;
    }
    match tag {
        Tag::Compound(entries) => {
            entries.retain(|key, value| {
                if is_server_only(&patch_component_name(key)) {
                    return false;
                }
                redact_server_only_value(value);
                true
            });
        }
        other => redact_server_only_value(other),
    }
}

fn redact_components_field(entries: &mut sunrise_core::nbt::Compound) {
    if !has_server_only() {
        return;
    }
    let (was_non_empty, now_empty) = match entries.get_str_mut("components") {
        Some(components) => {
            let was_non_empty = !matches!(components, Tag::Compound(inner) if inner.is_empty());
            redact_server_only_patch(components);
            (
                was_non_empty,
                matches!(components, Tag::Compound(inner) if inner.is_empty()),
            )
        }
        None => (false, false),
    };
    if was_non_empty && now_empty {
        entries.remove_str("components");
    }
}

fn redact_server_only_value(tag: &mut Tag) {
    match tag {
        Tag::Compound(entries) => {
            redact_components_field(entries);
            entries.for_each_mut(|_, value| redact_server_only_value(value));
        }
        Tag::List(items) => {
            for item in items {
                redact_server_only_value(item);
            }
        }
        _ => {}
    }
}

/// Redact server-only components from client-bound text, including `show_item`
/// hover patches nested in the text tree.
#[doc(hidden)]
pub fn redact_server_only_text(tag: &mut Tag) {
    if !has_server_only() {
        return;
    }
    match tag {
        Tag::Compound(entries) => {
            if let Some(hover) = entries.get_str_mut("hover_event") {
                redact_server_only_hover(hover);
            }
            redact_components_field(entries);
            entries.for_each_mut(|_, value| redact_server_only_text(value));
        }
        Tag::List(items) => {
            for item in items {
                redact_server_only_text(item);
            }
        }
        _ => {}
    }
}

/// A clone with server-only entries redacted, when any server-only type is registered.
pub(crate) fn redacted_text(tag: &Tag) -> Option<Tag> {
    has_server_only().then(|| {
        let mut tag = tag.clone();
        redact_server_only_text(&mut tag);
        tag
    })
}

fn redact_server_only_hover(hover: &mut Tag) {
    let Tag::Compound(entries) = hover else {
        redact_server_only_text(hover);
        return;
    };
    redact_components_field(entries);
    entries.for_each_mut(|_, value| redact_server_only_text(value));
}

// Generated retained-allocation traversals; regenerate with protocol-retained-gen.
impl crate::retained::OwnedHeap for Types {
    fn owned_heap_bytes(&self) -> usize {
        let Self {
            first,
            names,
            server_only,
        } = self;
        0usize
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(first))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(names))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(server_only))
    }
}
impl crate::retained::OwnedHeap for InstallError {
    fn owned_heap_bytes(&self) -> usize {
        match self {
            Self::InvalidRange => 0usize,
            Self::DuplicateName => 0usize,
            Self::InvalidName => 0usize,
            Self::AlreadyInstalled => 0usize,
        }
    }
}
// End generated retained traversals.
