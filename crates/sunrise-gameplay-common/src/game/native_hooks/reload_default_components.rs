use super::*;
use crate::game::packs_common::reload_files;
use mod_api::{
    __private::{BoundItemTags, game::*},
    DefaultComponentError, DefaultComponentOverrides, FileToIdConverter, ItemKey,
    ServerReloadContext,
};
use serde_json::Value;
use sunrise_items::items::{ItemInfo, Items};
use sunrise_level::datapack::{DataPack, DataPacks};
use sunrise_world::item_defaults::{DefaultOverrides, ItemDefaults, override_value};

pub fn native_reload_default_components(
    context: &dyn mod_api::DataLoadContext,
    register: impl FnMut(&mut dyn FnMut(&mut dyn DefaultComponentOverrides) -> bool),
) {
    crate::game::native_hooks::fire::fire_reload_default_components(context, register);
}

/// One data load's overrides over the startup defaults.
pub struct DefaultComponentEdits<'a> {
    data: &'a DataPacks,
    items: &'a Items,
    startup: &'a ItemDefaults,
    tags: BoundItemTags,
    accepted: DefaultOverrides,
    /// The running listener's edits, dropped if it fails.
    pending: DefaultOverrides,
}

impl<'a> DefaultComponentEdits<'a> {
    /// `items` has this load's item tags bound. None before the item keys are published.
    pub fn new(data: &'a DataPacks, items: &'a Items, startup: &'a ItemDefaults) -> Option<Self> {
        let registry = items.registry_order.iter().map(AsRef::as_ref).collect();
        Some(Self {
            data,
            items,
            startup,
            tags: BoundItemTags::bind(&items.item_tag_order, &registry)?,
            accepted: DefaultOverrides::new(),
            pending: DefaultOverrides::new(),
        })
    }

    /// Run one listener, keeping its edits only if it completes.
    pub fn register_listener(
        &mut self,
        listen: &mut dyn FnMut(&mut dyn DefaultComponentOverrides) -> bool,
    ) {
        let accepted = listen(self);
        let pending = std::mem::take(&mut self.pending);
        if accepted {
            // ORDER-FREE: sorted keys
            for (item, components) in pending {
                self.accepted.entry(item).or_default().extend(components);
            }
        }
    }

    /// What the listeners left different from the startup defaults.
    pub fn finish(mut self) -> DefaultOverrides {
        let startup = self.startup.entries();
        self.accepted.retain(|item, components| {
            components.retain(|id, value| startup[item.as_str()].get(id) != value.as_ref());
            !components.is_empty()
        });
        self.accepted
    }

    fn current(&self, item: &str, component: &str) -> Option<&Value> {
        [&self.pending, &self.accepted]
            .into_iter()
            .find_map(|edits| edits.get(item)?.get(component))
            .map_or_else(
                || self.startup.entries().get(item)?.get(component),
                Option::as_ref,
            )
    }

    /// `item`'s defaults with every edit so far.
    fn components(&self, item: &str) -> Value {
        let mut components = self.startup.entries()[item].clone();
        for edits in [&self.accepted, &self.pending] {
            // ORDER-FREE: sorted keys
            for (id, value) in edits.get(item).into_iter().flatten() {
                match value {
                    Some(value) => components[id.as_str()] = value.clone(),
                    None => drop(
                        components
                            .as_object_mut()
                            .and_then(|components| components.remove(id)),
                    ),
                }
            }
        }
        components
    }

    /// Check that the item still loads with the edit, then keep it for the running listener.
    fn edit(
        &mut self,
        item: ItemKey,
        component: &Identifier,
        value: Option<Value>,
    ) -> Result<(), DefaultComponentError> {
        let name = mod_api::__private::item_key_id(item)
            .filter(|name| self.startup.entries().contains_key(*name))
            .ok_or(DefaultComponentError::UnknownItem { item })?;
        let id = component.to_string();
        let registry = &self.items.component_registry;
        if !registry.ids("minecraft:data_component_type").contains(&id)
            && sunrise_protocol::item::custom::id(&id).is_none()
        {
            return Err(DefaultComponentError::UnknownComponent {
                component: component.clone(),
            });
        }
        let refused = |reason: String| DefaultComponentError::InvalidValue {
            item: Identifier::parse(name).expect("a registered item id"),
            component: component.clone(),
            reason,
        };
        let value = value
            .map(|value| override_value(&id, &value))
            .transpose()
            .map_err(refused)?;
        let mut candidate = self.components(name);
        match &value {
            Some(value) => candidate[id.as_str()] = value.clone(),
            None => {
                if let Some(components) = candidate.as_object_mut() {
                    components.remove(&id);
                }
            }
        }
        ItemInfo::check_components(name, &candidate).map_err(|error| refused(error.to_string()))?;
        self.pending
            .entry(name.to_owned())
            .or_default()
            .insert(id, value);
        Ok(())
    }
}

impl DefaultComponentOverrides for DefaultComponentEdits<'_> {
    fn files(&self, converter: &FileToIdConverter) -> ServerReloadContext {
        let listener = Identifier::parse("sunrise:reload_default_components").expect("a valid id");
        let pack = DataPack::from_source("data".into(), self.data.source().clone());
        ServerReloadContext::new(reload_files("data", &[&pack], &listener, converter))
    }
    fn items_in_tag(&self, tag: &Identifier) -> Option<&[ItemKey]> {
        self.tags.named(&tag.to_string())
    }
    fn is_in_tag(&self, item: ItemKey, tag: &Identifier) -> Option<bool> {
        self.tags.named_contains(&tag.to_string(), item)
    }
    fn component(&self, item: ItemKey, component: &Identifier) -> Option<&Value> {
        self.current(
            mod_api::__private::item_key_id(item)?,
            &component.to_string(),
        )
    }
    fn set(
        &mut self,
        item: ItemKey,
        component: &Identifier,
        value: Value,
    ) -> Result<(), DefaultComponentError> {
        self.edit(item, component, Some(value))
    }
    fn remove(
        &mut self,
        item: ItemKey,
        component: &Identifier,
    ) -> Result<(), DefaultComponentError> {
        self.edit(item, component, None)
    }
}
