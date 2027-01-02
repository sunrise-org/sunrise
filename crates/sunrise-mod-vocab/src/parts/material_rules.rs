// exports: none
use super::*;
/// The material condition types registered at startup, for the executable to
/// hand to the engine's condition type table.
pub(crate) fn installed_material_condition_type_list()
-> &'static [crate::world::material_rule::MaterialConditionTypeInfo] {
    installed().map_or(&[], |installed| {
        installed.material_condition_types.as_slice()
    })
}

/// The material rule types registered at startup, for the executable to hand
/// to the engine's rule type table.
pub(crate) fn installed_material_rule_type_list()
-> &'static [crate::world::material_rule::MaterialRuleTypeInfo] {
    installed().map_or(&[], |installed| installed.material_rule_types.as_slice())
}

impl dyn Registrar + '_ {
    /// Register material condition type `name` (`slope_condition` or
    /// `mymod:slope_condition`): a noise-settings condition with
    /// `"type": "modid:slope_condition"` then decodes and runs by `ty`'s code
    /// beside vanilla's conditions. A bare name uses this mod's namespace; an
    /// explicit valid `namespace:path` keeps its namespace. A malformed name,
    /// a `minecraft:` type and an id registered twice refuse the mods at
    /// startup, naming the mod.
    pub fn register_material_condition_type<T: crate::MaterialConditionType>(
        &mut self,
        name: &str,
        ty: T,
    ) {
        self.add_material_condition_type(name, Arc::new(ty));
    }
    /// Register material rule type `name` (`ash_crust` or `mymod:ash_crust`):
    /// a noise-settings rule with `"type": "modid:ash_crust"` then decodes and
    /// runs by `ty`'s code beside vanilla's rules. A bare name uses this mod's
    /// namespace; an explicit valid `namespace:path` keeps its namespace. A
    /// malformed name, a `minecraft:` type and an id registered twice refuse
    /// the mods at startup, naming the mod.
    pub fn register_material_rule_type<T: crate::MaterialRuleType>(&mut self, name: &str, ty: T) {
        self.add_material_rule_type(name, Arc::new(ty));
    }
}

/// Registrar operations for material conditions and rules.
pub trait MaterialRulesRegistrar {
    /// Register material condition type `name` with `ty`; mods reach it
    /// through `register_material_condition_type`.
    fn add_material_condition_type(
        &mut self,
        name: &str,
        ty: Arc<dyn crate::MaterialConditionType>,
    );
    /// Register material rule type `name` with `ty`; mods reach it through
    /// `register_material_rule_type`.
    fn add_material_rule_type(&mut self, name: &str, ty: Arc<dyn crate::MaterialRuleType>);
}
