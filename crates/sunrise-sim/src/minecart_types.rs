//! The minecart types content mods add: each copies a vanilla minecart, whose
//! behavior it keeps, and names its own items, displayed block and menu.
use std::sync::OnceLock;

use mod_api::{__private::entity_types as vt, EntityTypeKey};
use sunrise_mod_package::content::{EntityType, MinecartPlacement};

use crate::store::classes_generated::{KindSpec, kind_spec};

/// A content minecart's registered entity type and what sets it apart from its template.
#[derive(Debug, PartialEq)]
pub struct MinecartType {
    pub id: &'static str,
    /// The vanilla minecart it behaves as.
    pub template: &'static str,
    /// `getDropItem`; also what places it, as `placement` says.
    pub item: &'static str,
    /// `getPickResult`.
    pub pick_item: &'static str,
    /// Whether a dispenser puts `item` on a rail as this cart.
    pub dispensable: bool,
    pub placement: MinecartPlacement,
    /// `getDefaultDisplayBlockState`'s block, when not the template's.
    pub display_block: Option<&'static str>,
    /// Whether the default block shows whatever `DisplayState` holds.
    pub display_block_fixed: bool,
    /// `getDefaultDisplayOffset`, when not the template's.
    pub display_offset: Option<i32>,
    /// Translation key of the menu's title, whatever the cart is named: the declared
    /// `title`, else its `display_name`.
    pub title: Option<&'static str>,
    /// `EntityAttachment.PASSENGER`'s points; none is the top of the cart's box.
    pub passenger_attachments: Vec<[f32; 3]>,
    /// The menu it opens, when not the template's.
    pub menu: Option<&'static str>,
    key: OnceLock<EntityTypeKey>,
}

impl MinecartType {
    /// The type a content mod's declaration describes; `None` when it is not a minecart.
    pub fn from_content(t: &EntityType) -> Option<Self> {
        let leak = |s: &String| -> &'static str { Box::leak(s.clone().into_boxed_str()) };
        if !t.is_minecart() {
            return None;
        }
        let template = leak(&t.template);
        Some(Self {
            id: leak(&t.id),
            template,
            item: leak(t.item.as_ref()?),
            // A minecart's item has its type's id.
            pick_item: t.pick_item.as_ref().map_or(template, leak),
            dispensable: t.dispensable.unwrap_or(false),
            placement: t.placement(),
            display_block: t.display_block.as_ref().map(leak),
            display_block_fixed: t.display_block_fixed.unwrap_or(false),
            display_offset: t.display_offset,
            title: t.title.as_ref().or(t.display_name.as_ref()).map(leak),
            passenger_attachments: t.passenger_attachments.clone(),
            menu: t.menu.as_ref().map(leak),
            key: OnceLock::new(),
        })
    }
    /// The type's registry key, once the entity registry is resolved.
    pub fn key(&self) -> EntityTypeKey {
        *self
            .key
            .get()
            .expect("minecart types are bound with the entity registry")
    }
}

static TYPES: OnceLock<Vec<MinecartType>> = OnceLock::new();

/// Registers the minecarts among the content mods' entity types, once per process
/// (false when it already was).
pub fn register_minecart_types<'a>(types: impl IntoIterator<Item = &'a EntityType>) -> bool {
    if TYPES.get().is_some() {
        return false;
    }
    let types = types.into_iter().filter_map(MinecartType::from_content);
    TYPES.set(types.collect()).is_ok()
}

/// Gives each registered minecart type its entity registry key.
pub fn bind_minecart_type_keys(
    key: impl Fn(&str) -> Option<EntityTypeKey>,
) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for t in minecart_types() {
        match key(t.id) {
            Some(key) => {
                let _ = t.key.set(key);
            }
            None => errors.push(format!(
                "minecart type {} has no entity registry slot",
                t.id
            )),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// The content mods' minecart types, in registry order.
pub fn minecart_types() -> &'static [MinecartType] {
    TYPES.get().map_or(&[], Vec::as_slice)
}

/// The mod minecart with entity type `id`; out of line, as vanilla's never are.
#[cold]
#[inline(never)]
pub fn minecart_type(id: &str) -> Option<&'static MinecartType> {
    minecart_types().iter().find(|t| t.id == id)
}

/// The mod minecart of registry key `key`.
#[cold]
#[inline(never)]
pub fn minecart_type_by_key(key: EntityTypeKey) -> Option<&'static MinecartType> {
    minecart_types().iter().find(|t| t.key.get() == Some(&key))
}

/// The generated spec of the minecart `kind` copies, when a mod minecart is what it is.
#[cold]
#[inline(never)]
pub fn template_spec(kind: EntityTypeKey) -> Option<&'static KindSpec> {
    kind_spec(vt::vanilla_key(minecart_type_by_key(kind)?.template)?)
}

/// The generated spec `kind` behaves as: its own, or its template's for a mod minecart.
/// Its `id` is the template's then. Other mod kinds have none and are known by the body
/// they hold.
#[inline]
pub fn behavior_spec(kind: EntityTypeKey) -> Option<&'static KindSpec> {
    kind_spec(kind).or_else(|| template_spec(kind))
}
