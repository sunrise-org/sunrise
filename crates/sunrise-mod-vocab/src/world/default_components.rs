//! A world's overrides of the items' default components.
use crate::{FileToIdConverter, Identifier, ItemKey, ServerReloadContext};
use serde_json::Value;

/// One data load's item default components, as `reload_default_components` hands them out.
/// Reads include the edits made so far in this load. Nothing is live until the load succeeds.
pub trait DefaultComponentOverrides {
    /// Read `converter`'s files from the selected data packs, the winning pack's for each id.
    fn files(&self, converter: &FileToIdConverter) -> ServerReloadContext;
    /// The items of the item tag `tag` (`minecraft:logs`, without `#`) in tag order.
    /// None for a tag this load does not have.
    fn items_in_tag(&self, tag: &Identifier) -> Option<&[ItemKey]>;
    /// Whether `item` is in the item tag `tag`. None for a tag this load does not have.
    fn is_in_tag(&self, item: ItemKey, tag: &Identifier) -> Option<bool>;
    /// The default value of `item`'s component `component` in its persistent JSON form,
    /// None when the item has no such default.
    fn component(&self, item: ItemKey, component: &Identifier) -> Option<&Value>;
    /// Make `value` the default of `item`'s component `component`, in its persistent JSON form.
    /// `minecraft:max_stack_size` takes 1 to `i32::MAX`, as `modify_default_components` does.
    /// A refused value leaves the default as it was.
    fn set(
        &mut self,
        item: ItemKey,
        component: &Identifier,
        value: Value,
    ) -> Result<(), DefaultComponentError>;
    /// Take the default component `component` from `item`; absent already is no error.
    fn remove(
        &mut self,
        item: ItemKey,
        component: &Identifier,
    ) -> Result<(), DefaultComponentError>;
}

/// Why an override of a default component was refused.
// no wire: reports a local data load's refusal to the mod that asked.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DefaultComponentError {
    /// This load has no item with that key.
    UnknownItem {
        /// The key asked for.
        item: ItemKey,
    },
    /// No component type has that id.
    UnknownComponent {
        /// The id asked for.
        component: Identifier,
    },
    /// The component's codec refuses the value for that item.
    InvalidValue {
        /// The item's id.
        item: Identifier,
        /// The component's id.
        component: Identifier,
        /// What the codec refused.
        reason: String,
    },
}
impl std::fmt::Display for DefaultComponentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownItem { item } => write!(f, "unknown item {item:?}"),
            Self::UnknownComponent { component } => {
                write!(f, "unknown data component type {component}")
            }
            Self::InvalidValue {
                item,
                component,
                reason,
            } => write!(f, "invalid default {component} for {item}: {reason}"),
        }
    }
}
impl std::error::Error for DefaultComponentError {}
