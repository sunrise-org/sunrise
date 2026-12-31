use crate::game::server_side::entity_io::{
    family_known_keys, overlay_unknown_view_on_save, unknown_nbt_view,
};
use mod_api::{EntityRef, EntityTypeKey, HookId, Incarnation};
use sunrise_core::nbt::{Compound, JavaString, Tag};
use sunrise_gameplay_common::game::native_entity_refs_common::{store_family, store_kind_id};
use sunrise_gameplay_common::game::native_hooks::block_entity_save_additional::is_storable;
use sunrise_sim::projectiles::{is_declared_arrow_id, is_declared_thrown_id};
use sunrise_sim::store::{codec::BASE_KNOWN_KEYS, family::Family, key::EntityKey};

/// What `ThrowableItemProjectile` and `Projectile` save beside the `Entity` fields.
const THROWN_FIELDS: &[&str] = &["Owner", "LeftOwner", "HasBeenShot", "can_break", "Item"];

/// What `AbstractArrow` and `Projectile` save beside the `Entity` fields.
const ARROW_FIELDS: &[&str] = &[
    "Owner",
    "LeftOwner",
    "HasBeenShot",
    "can_break",
    "life",
    "inBlockState",
    "shake",
    "inGround",
    "pickup",
    "damage",
    "crit",
    "PierceLevel",
    "SoundEvent",
    "item",
    "weapon",
];

/// An `Entity` field [`BASE_KNOWN_KEYS`] leaves to the families.
const INVULNERABLE_TIME: &str = "invulnerable_time";

/// The id of the mod entity type `kind` and the fields its family saves itself, when a part of
/// that type implements `hook`; none for every vanilla type and for mod mobs.
pub(super) fn hears(
    hook: HookId,
    kind: EntityTypeKey,
) -> Option<(&'static str, &'static [&'static str])> {
    if !mod_api::__private::has_part_hook(hook) {
        return None;
    }
    let id = store_kind_id(kind)?;
    let engine = match store_family(kind)? {
        Family::General => family_known_keys(kind),
        Family::Projectile if is_declared_thrown_id(id) => THROWN_FIELDS,
        Family::Projectile if is_declared_arrow_id(id) => ARROW_FIELDS,
        _ => return None,
    };
    let name = match hook {
        HookId::EntitySaveAdditional => "entity_save_additional",
        _ => "entity_load_additional",
    };
    mod_api::__private::entity_part_hooked(hook, name, id).then_some((id, engine))
}

/// Whether the top-level field `name` belongs to the mod: neither the shared `Entity` codec, the
/// family codec (`engine`) nor Sunrise's own bookkeeping writes it.
pub(super) fn own_field(name: &JavaString, engine: &[&str]) -> bool {
    name.to_string().ok().is_none_or(|name| {
        !name.starts_with("sunrise:")
            && name != INVULNERABLE_TIME
            && !BASE_KNOWN_KEYS.contains(&name.as_str())
            && !engine.contains(&name.as_str())
    })
}

/// The mod's fields of a general record about to load, which its next save starts from like a
/// projectile's kept fields; empty when no part of the type saves or loads any.
pub(in crate::game) fn kept_additional(kind: EntityTypeKey, saved: &Tag) -> Vec<(String, Tag)> {
    let (Some((_, engine)), Tag::Compound(saved)) = (
        hears(HookId::EntitySaveAdditional, kind)
            .or_else(|| hears(HookId::EntityLoadAdditional, kind)),
        saved,
    ) else {
        return Vec::new();
    };
    saved
        .iter()
        .filter(|(name, _)| own_field(name, engine))
        .filter_map(|(name, value)| Some((name.to_string().ok()?, value.clone())))
        .collect()
}

impl crate::game::ServerGame<'_> {
    /// `Entity.addAdditionalSaveData` as the entity type's parts write it. Server-side.
    pub(in crate::game) fn native_entity_save_additional(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        call: mod_api::__private::EntitySaveAdditionalCall<'_>,
        kind: &str,
    ) {
        self.fire_entity_save_additional(lp, call, kind);
    }

    /// The handle of a resident entity, also one already marked as unloading with its chunk.
    pub(super) fn saved_entity_ref(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> Option<EntityRef> {
        let epoch = self.common.native_lifecycle.epoch()?;
        let id = lp.common.lv.store.base(key)?.id;
        Some(mod_api::__private::game::entity_ref(
            epoch,
            id,
            Incarnation::ENTITY,
        ))
    }

    /// Lets the parts of the mod entity `key` write their fields into its save `tag`. Without such
    /// a part `tag` is not touched.
    pub(in crate::game) fn write_entity_additional(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        tag: &mut Tag,
    ) {
        let Some((kind, engine)) = lp
            .common
            .lv
            .store
            .base(key)
            .and_then(|base| hears(HookId::EntitySaveAdditional, base.kind))
        else {
            return;
        };
        let Tag::Compound(out) = tag else {
            return;
        };
        let stored: Compound = out
            .iter()
            .filter(|(name, _)| own_field(name, engine))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let Some(written) = self.ask_entity_additional(lp, key, (kind, engine), &stored) else {
            return;
        };
        out.retain(|name, _| !own_field(name, engine));
        out.extend(written);
    }

    /// The mod's fields of `key` as its save would write them, for the copy `Entity.restoreFrom`
    /// loads in another dimension; none when no part would hear that load.
    pub(in crate::game) fn carried_entity_additional(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> Option<Tag> {
        let kind = lp.common.lv.store.base(key)?.kind;
        let (_, engine) = hears(HookId::EntityLoadAdditional, kind)?;
        let mut tag = Tag::Compound(Compound::new());
        if let Some(stored) = unknown_nbt_view(&lp.common.lv.store, key) {
            overlay_unknown_view_on_save(stored, engine, &mut tag);
        }
        self.write_entity_additional(lp, key, &mut tag);
        Some(tag)
    }

    /// Runs the listeners on a copy of `stored`; none when they changed nothing or left something
    /// no save can hold.
    fn ask_entity_additional(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        (kind, engine): (&str, &[&str]),
        stored: &Compound,
    ) -> Option<Compound> {
        let entity = self.saved_entity_ref(lp, key)?;
        let mut written = stored.clone();
        self.native_entity_save_additional(
            lp,
            mod_api::__private::EntitySaveAdditionalCall {
                entity,
                tag: &mut written,
            },
            kind,
        );
        if !is_storable(&written) {
            log::warn!("entity_save_additional: refused malformed fields for {kind} {entity:?}");
            sunrise_core::nbt::discard_tag(Tag::Compound(written));
            return None;
        }
        written.retain(|name, _| own_field(name, engine));
        (written != *stored).then_some(written)
    }
}
