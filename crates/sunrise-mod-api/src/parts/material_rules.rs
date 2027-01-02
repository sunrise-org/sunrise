//! Concrete authoring extracted verbatim from the vocabulary layer.
use super::*;

/// Fixtures that tests of other crates use to install Parts.
#[cfg(any(test, feature = "testing"))]
pub mod tests {
    #[cfg(test)]
    use super::*;
    #[cfg(test)]
    use crate::*;

    /// Explicit namespaces succeed. A material condition or rule type
    /// registered twice, under `minecraft:`, or without a name is refused at
    /// startup, naming the mod.
    #[test]
    pub(crate) fn duplicate_builtin_and_invalid_material_types_refuse_registration() {
        #[derive(Debug)]
        struct Always;
        #[derive(Debug)]
        struct AlwaysEvaluator;
        impl mod_api::MaterialCondition for Always {
            fn compile(
                &self,
                _: &mut dyn mod_api::MaterialCompileContext,
            ) -> Result<
                Box<dyn mod_api::MaterialConditionEvaluator>,
                mod_api::MaterialRuleError,
            > {
                Ok(Box::new(AlwaysEvaluator))
            }
        }
        impl mod_api::MaterialConditionEvaluator for AlwaysEvaluator {
            fn test(
                &mut self,
                _: &mut dyn mod_api::MaterialEvalContext,
            ) -> Result<bool, mod_api::MaterialRuleError> {
                Ok(true)
            }
        }
        struct AlwaysType;
        impl mod_api::MaterialConditionType for AlwaysType {
            fn decode(
                &self,
                _: &dyn mod_api::MaterialDecodeContext,
                _: &sunrise_core::nbt::Tag,
            ) -> Result<std::sync::Arc<dyn mod_api::MaterialCondition>, mod_api::MaterialRuleError>
            {
                Ok(std::sync::Arc::new(Always))
            }
        }
        #[derive(Debug)]
        struct FallThrough;
        #[derive(Debug)]
        struct FallThroughEvaluator;
        impl mod_api::MaterialRule for FallThrough {
            fn compile(
                &self,
                _: &mut dyn mod_api::MaterialCompileContext,
            ) -> Result<Box<dyn mod_api::MaterialRuleEvaluator>, mod_api::MaterialRuleError> {
                Ok(Box::new(FallThroughEvaluator))
            }
        }
        impl mod_api::MaterialRuleEvaluator for FallThroughEvaluator {
            fn apply(
                &mut self,
                _: &mut dyn mod_api::MaterialEvalContext,
            ) -> Result<Option<mod_api::BlockState>, mod_api::MaterialRuleError> {
                Ok(None)
            }
        }
        struct FallThroughType;
        impl mod_api::MaterialRuleType for FallThroughType {
            fn decode(
                &self,
                _: &dyn mod_api::MaterialDecodeContext,
                _: &sunrise_core::nbt::Tag,
            ) -> Result<std::sync::Arc<dyn mod_api::MaterialRule>, mod_api::MaterialRuleError>
            {
                Ok(std::sync::Arc::new(FallThrough))
            }
        }
        struct Valid;
        #[mod_api::__subscriptions]
        impl Hooks for Valid {
            fn register(&self, r: &mut dyn Registrar, _: &mod_api::RegistrationContext) {
                r.register_material_condition_type("slope_condition", AlwaysType);
                r.register_material_condition_type("other:slope_condition", AlwaysType);
                r.register_material_rule_type("ash_crust", FallThroughType);
                r.register_material_rule_type("other:ash_crust", FallThroughType);
            }
        }
        crate::parts::tests::install_parts_fixture(&[ModEntry::new("test", Box::new(Valid))])
            .unwrap();
        let conditions = crate::__private::material_condition_type_declarations();
        assert_eq!(
            conditions
                .iter()
                .map(|(id, owner, _)| (id.as_str(), *owner))
                .collect::<Vec<_>>(),
            [
                ("test:slope_condition", "test"),
                ("other:slope_condition", "test")
            ]
        );
        let rules = crate::__private::material_rule_type_declarations();
        assert_eq!(
            rules
                .iter()
                .map(|(id, owner, _)| (id.as_str(), *owner))
                .collect::<Vec<_>>(),
            [("test:ash_crust", "test"), ("other:ash_crust", "test")]
        );

        struct Invalid;
        #[mod_api::__subscriptions]
        impl Hooks for Invalid {
            fn register(&self, r: &mut dyn Registrar, _: &mod_api::RegistrationContext) {
                r.register_material_condition_type("slope_condition", AlwaysType);
                r.register_material_condition_type("slope_condition", AlwaysType);
                r.register_material_condition_type("minecraft:steep", AlwaysType);
                r.register_material_condition_type("", AlwaysType);
                r.register_material_rule_type("ash_crust", FallThroughType);
                r.register_material_rule_type("ash_crust", FallThroughType);
                r.register_material_rule_type("minecraft:block", FallThroughType);
                r.register_material_rule_type("", FallThroughType);
            }
        }
        let errors = install_parts(
            &[ModEntry::new("test", Box::new(Invalid))],
            &crate::parts::tests::rule_schema(),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(errors.len(), 6, "{errors:?}");
        assert!(
            errors[0].contains(
                "test registered material condition type test:slope_condition twice, already registered by test"
            )
        );
        assert!(
            errors[1].contains("test registered built-in material condition type minecraft:steep")
        );
        assert!(errors[2].contains("invalid identifier \"test:\""));
        assert!(errors[3].contains(
            "test registered material rule type test:ash_crust twice, already registered by test"
        ));
        assert!(errors[4].contains("test registered built-in material rule type minecraft:block"));
        assert!(errors[5].contains("invalid identifier \"test:\""));
    }

    /// Two mods registering the same material type refuse, naming both mods.
    #[test]
    pub(crate) fn duplicate_material_types_across_mods_name_both() {
        struct AlwaysType;
        impl mod_api::MaterialConditionType for AlwaysType {
            fn decode(
                &self,
                _: &dyn mod_api::MaterialDecodeContext,
                _: &sunrise_core::nbt::Tag,
            ) -> Result<std::sync::Arc<dyn mod_api::MaterialCondition>, mod_api::MaterialRuleError>
            {
                Err(mod_api::MaterialRuleError::new(std::io::Error::other(
                    "fixture",
                )))
            }
        }
        struct First;
        #[mod_api::__subscriptions]
        impl Hooks for First {
            fn register(&self, r: &mut dyn Registrar, _: &mod_api::RegistrationContext) {
                r.register_material_condition_type("shared:slope_condition", AlwaysType);
            }
        }
        struct Second;
        #[mod_api::__subscriptions]
        impl Hooks for Second {
            fn register(&self, r: &mut dyn Registrar, _: &mod_api::RegistrationContext) {
                r.register_material_condition_type("shared:slope_condition", AlwaysType);
            }
        }
        let errors = install_parts(
            &[
                ModEntry::new("first", Box::new(First)),
                ModEntry::new("second", Box::new(Second)),
            ],
            &crate::parts::tests::rule_schema(),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("second"));
        assert!(errors[0].contains("first"));
        assert!(errors[0].contains("shared:slope_condition"));
    }
}

impl MaterialRulesRegistrar for PartRegistrar {
    fn add_material_condition_type(
        &mut self,
        name: &str,
        ty: Arc<dyn crate::MaterialConditionType>,
    ) {
        let id = match self.declaration_id(name) {
            Ok(id) => id,
            Err(reason) => {
                self.refused.push(reason);
                return;
            }
        };
        if id.starts_with("minecraft:") {
            self.refused.push(format!(
                "{} registered built-in material condition type {id}",
                self.mod_id
            ));
            return;
        }
        if let Some(existing) = self.material_condition_types.iter().find(|t| *t.id == *id) {
            self.refused.push(format!(
                "{} registered material condition type {id} twice, already registered by {}",
                self.mod_id, existing.mod_id
            ));
            return;
        }
        self.material_condition_types
            .push(MaterialConditionTypeInfo {
                id: id.into(),
                mod_id: self.mod_id,
                ty,
            });
    }
    fn add_material_rule_type(&mut self, name: &str, ty: Arc<dyn crate::MaterialRuleType>) {
        let id = match self.declaration_id(name) {
            Ok(id) => id,
            Err(reason) => {
                self.refused.push(reason);
                return;
            }
        };
        if id.starts_with("minecraft:") {
            self.refused.push(format!(
                "{} registered built-in material rule type {id}",
                self.mod_id
            ));
            return;
        }
        if let Some(existing) = self.material_rule_types.iter().find(|t| *t.id == *id) {
            self.refused.push(format!(
                "{} registered material rule type {id} twice, already registered by {}",
                self.mod_id, existing.mod_id
            ));
            return;
        }
        self.material_rule_types.push(MaterialRuleTypeInfo {
            id: id.into(),
            mod_id: self.mod_id,
            ty,
        });
    }
}
