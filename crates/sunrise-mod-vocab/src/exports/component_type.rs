pub use item::component_type::{
    ComponentCodec, ComponentKey, ComponentKeyError, ComponentSync, ComponentType, EncodingKey,
};
pub use item::shared_component::SharedComponent;
mod __private {
    pub use crate::item::shared_component::{
        SharedComponents, first_shared_value, has_shared_components, is_shared_component,
        new_shared_component,
    };
}
