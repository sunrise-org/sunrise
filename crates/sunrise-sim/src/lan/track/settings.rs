use super::lifecycle::TrackClock;
use crate::fast_hash::FxHashMap;
use crate::store::classes_generated::{KINDS, KindSpec, kind_spec};
use mod_api::EntityTypeKey;
use std::sync::OnceLock;
use sunrise_mod_package::content::EntityType;

/// A content entity type's own tracking settings; what it leaves out is its template's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnTracking {
    /// `EntityType.clientTrackingRange`, in chunks.
    pub range: Option<u8>,
    /// `EntityType.updateInterval`, in ticks.
    pub interval: Option<u32>,
}

impl From<&EntityType> for OwnTracking {
    fn from(declared: &EntityType) -> Self {
        Self {
            range: declared.client_tracking_range,
            interval: declared.update_interval,
        }
    }
}

#[derive(Clone, Copy)]
struct Registered {
    template: Option<EntityTypeKey>,
    own: OwnTracking,
}

impl Registered {
    fn settings(self) -> (u8, u32, bool) {
        let (range, interval, deltas) = self
            .template
            .and_then(kind_spec)
            .map_or(BUILDER_DEFAULTS, spec_settings);
        (
            self.own.range.unwrap_or(range),
            self.own.interval.unwrap_or(interval),
            deltas,
        )
    }
}

/// `EntityType.Builder`'s own range and interval, and `trackDeltas` of a type it doesn't name.
const BUILDER_DEFAULTS: (u8, u32, bool) = (5, 3, true);

fn spec_settings(spec: &KindSpec) -> (u8, u32, bool) {
    (
        spec.traits.tracking_range,
        spec.traits.update_interval,
        spec.traits.sends_velocity_updates,
    )
}

struct RegisteredTemplates {
    sorted: Vec<(&'static str, &'static str)>,
    kinds: FxHashMap<&'static str, Registered>, // LOOKUP
}

static TEMPLATES: OnceLock<RegisteredTemplates> = OnceLock::new();
static VANILLA_KINDS: OnceLock<FxHashMap<&'static str, EntityTypeKey>> = OnceLock::new(); // LOOKUP

fn vanilla_kind_by_name(kind: &str) -> Option<EntityTypeKey> {
    VANILLA_KINDS
        .get_or_init(|| KINDS.iter().map(|spec| (spec.id, spec.kind)).collect())
        .get(kind)
        .copied()
}

// Registers content-mod entity types' templates and own tracking settings once per process.
pub fn register_templates(types: impl IntoIterator<Item = (String, String, OwnTracking)>) -> bool {
    if TEMPLATES.get().is_some() {
        return false;
    }
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let mut sorted = Vec::new();
    let mut kinds = FxHashMap::default(); // LOOKUP
    for (id, template, own) in types {
        let (id, base) = (leak(id), leak(template));
        let template = vanilla_kind_by_name(base);
        sorted.push((id, base));
        kinds.insert(id, Registered { template, own });
    }
    sorted.sort_unstable();
    TEMPLATES.set(RegisteredTemplates { sorted, kinds }).is_ok()
}

pub fn templates() -> &'static [(&'static str, &'static str)] {
    TEMPLATES.get().map_or(&[], |t| t.sorted.as_slice())
}

pub fn has_template(kind: &str) -> bool {
    TEMPLATES.get().is_some_and(|t| t.kinds.contains_key(kind))
}

fn registered(kind: &str) -> Option<Registered> {
    TEMPLATES.get()?.kinds.get(kind).copied()
}

fn template_kind(kind: &str) -> Option<EntityTypeKey> {
    registered(kind)?.template
}

/// What the registered type `kind` declares itself; nothing for any other.
pub fn own_tracking(kind: &str) -> OwnTracking {
    registered(kind).map_or_else(OwnTracking::default, |t| t.own)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct General {
    pub range: i32,
    pub interval: u32,
}

impl From<&mod_api::__private::GeneralEntityTypeDeclaration> for General {
    fn from(declared: &mod_api::__private::GeneralEntityTypeDeclaration) -> Self {
        Self {
            range: declared.tracking_chunks.max(0),
            interval: match declared.update_interval {
                i32::MAX => 0,
                n => u32::try_from(n).unwrap_or(0),
            },
        }
    }
}

/// A vanilla kind's tracking settings; a mod type's are its own, else its template's.
pub fn settings_for_kind(kind: EntityTypeKey) -> (u8, u32, bool) {
    if let Some(spec) = kind_spec(kind) {
        return spec_settings(spec);
    }
    mod_api::__private::entity_type_name(kind)
        .and_then(registered)
        .map_or(BUILDER_DEFAULTS, Registered::settings)
}

pub fn clock_for_kind(kind: EntityTypeKey) -> TrackClock {
    let (tracking_range, update_interval, track_deltas) = settings_for_kind(kind);
    TrackClock {
        tick_count: 0,
        update_interval,
        tracking_range,
        track_deltas,
    }
}

pub fn kind_by_name(kind: &str) -> Option<EntityTypeKey> {
    vanilla_kind_by_name(kind).or_else(|| template_kind(kind))
}

pub fn settings_by_name(kind: &str) -> (u8, u32, bool) {
    if let Some(vanilla) = vanilla_kind_by_name(kind) {
        return settings_for_kind(vanilla);
    }
    registered(kind).map_or(BUILDER_DEFAULTS, Registered::settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mod_api::__private::entity_types as vt;

    /// Entity-type registries are set once per process, so the body runs in a fresh child process.
    #[test]
    #[ignore = "daily"]
    fn a_mod_type_tracks_with_its_templates_settings() {
        if !crate::fresh_process::in_fresh_test_process(
            "lan::track::settings::tests::a_mod_type_tracks_with_its_templates_settings",
        ) {
            return;
        }
        mod_api::__private::resolve_entity_types(
            vt::VANILLA_NAMES.iter().copied().chain([
                "ruby:hound",
                "ruby:bolt",
                "ruby:orphan",
                "ruby:cart",
                "ruby:dart",
            ]),
            |_| None,
        )
        .unwrap();
        let inherited = OwnTracking::default();
        assert!(register_templates([
            ("ruby:bolt".into(), "minecraft:snowball".into(), inherited),
            ("ruby:hound".into(), "minecraft:villager".into(), inherited),
            (
                "ruby:cart".into(),
                "minecraft:hopper_minecart".into(),
                OwnTracking {
                    range: Some(5),
                    interval: None,
                },
            ),
            (
                "ruby:dart".into(),
                "minecraft:arrow".into(),
                OwnTracking {
                    range: None,
                    interval: Some(7),
                },
            ),
        ]));
        let key = |id| mod_api::__private::resolved_entity_type_key(id).unwrap();
        assert_eq!(settings_for_kind(vt::VILLAGER), (10, 3, true));
        assert_eq!(settings_for_kind(key("ruby:hound")), (10, 3, true));
        assert_eq!(
            settings_for_kind(key("ruby:bolt")),
            settings_for_kind(vt::SNOWBALL)
        );
        assert_eq!(clock_for_kind(key("ruby:hound")).tracking_range, 10);
        // `EntityType.Builder.clientTrackingRange` and `updateInterval` each replace one value.
        assert_eq!(settings_for_kind(vt::HOPPER_MINECART), (8, 3, true));
        assert_eq!(settings_for_kind(key("ruby:cart")), (5, 3, true));
        assert_eq!(settings_for_kind(vt::ARROW), (4, 20, true));
        assert_eq!(settings_for_kind(key("ruby:dart")), (4, 7, true));
        let clock = clock_for_kind(key("ruby:dart"));
        assert_eq!((clock.tracking_range, clock.update_interval), (4, 7));
        for id in ["ruby:cart", "ruby:dart", "ruby:hound"] {
            assert_eq!(settings_by_name(id), settings_for_kind(key(id)), "{id}");
        }
        // A registered type with no template keeps the default settings.
        assert_eq!(settings_for_kind(key("ruby:orphan")), (5, 3, true));
    }
}
