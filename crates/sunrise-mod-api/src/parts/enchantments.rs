//! Validation for the shared load-owned enchantment definition declarations.
use super::*;

impl EnchantmentsRegistrar for PartRegistrar {
    fn register_enchantment_definition(
        &mut self,
        mut definition: crate::EnchantmentDefinition,
    ) -> Result<(), crate::DeclarationError> {
        use crate::DeclarationError;
        let id = qualified(self.mod_id, &definition.id);
        let result = (|| {
            if mod_vocab::__private::parts_installation::parts_installed()
                && !REGISTERING_KEYS.with_borrow(Option::is_some)
            {
                return Err(DeclarationError::RegistrationClosed { id });
            }
            if crate::Identifier::parse_namespaced(&id).is_none() {
                return Err(DeclarationError::InvalidId { id });
            }
            if id.starts_with("minecraft:") {
                return Err(DeclarationError::Rejected {
                    id,
                    reason: "the minecraft namespace is reserved for vanilla enchantments".into(),
                });
            }
            if self
                .enchantments
                .iter()
                .any(|declared| declared.definition.id == id)
            {
                return Err(DeclarationError::Rejected {
                    id,
                    reason: "duplicate enchantment definition".into(),
                });
            }
            if let Err(reason) = mod_vocab::__private::validate_enchantment_definition(&definition) {
                return Err(DeclarationError::Rejected {
                    id: id.clone(),
                    reason,
                });
            }
            definition.id = id;
            self.enchantments
                .push(mod_vocab::__private::RegisteredEnchantmentDefinition {
                    mod_id: self.mod_id.to_owned(),
                    definition,
                });
            Ok(())
        })();
        result.inspect_err(|error| {
            self.refused.push(format!(
                "mod {} enchantment definition refused: {error}",
                self.mod_id
            ));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(id: &str) -> crate::EnchantmentDefinition {
        let mut definition = crate::EnchantmentDefinition::new(id);
        definition.supported_items = vec!["minecraft:diamond_sword".into()];
        definition
    }

    #[test]
    fn enchantment_registration_qualifies_a_bare_path_with_the_mod_namespace() {
        let mut registrar = PartRegistrar::new("demo");
        registrar
            .register_enchantment_definition(definition("sharpness"))
            .unwrap();
        assert_eq!(registrar.enchantments.len(), 1);
        assert_eq!(registrar.enchantments[0].mod_id, "demo");
        assert_eq!(registrar.enchantments[0].definition.id, "demo:sharpness");
        assert_eq!(
            registrar.enchantments[0].definition.supported_items,
            ["minecraft:diamond_sword"]
        );
    }

    #[test]
    fn enchantment_registration_keeps_an_explicit_namespace() {
        let mut registrar = PartRegistrar::new("demo");
        registrar
            .register_enchantment_definition(definition("other:sharpness"))
            .unwrap();
        assert_eq!(registrar.enchantments[0].definition.id, "other:sharpness");
    }

    #[test]
    fn enchantment_registration_refuses_a_duplicate_from_the_same_mod() {
        let mut registrar = PartRegistrar::new("demo");
        registrar
            .register_enchantment_definition(definition("sharpness"))
            .unwrap();
        assert_eq!(
            registrar.register_enchantment_definition(definition("demo:sharpness")),
            Err(crate::DeclarationError::Rejected {
                id: "demo:sharpness".into(),
                reason: "duplicate enchantment definition".into(),
            })
        );
        assert_eq!(registrar.enchantments.len(), 1);
        assert_eq!(registrar.enchantments[0].definition.id, "demo:sharpness");
        assert_eq!(registrar.enchantments[0].mod_id, "demo");
    }

    #[test]
    fn enchantment_registration_refuses_a_duplicate_from_another_mod() {
        let mut registrar = PartRegistrar::new("first");
        registrar
            .register_enchantment_definition(definition("sharpness"))
            .unwrap();
        registrar.mod_id = "second";
        assert_eq!(
            registrar.register_enchantment_definition(definition("first:sharpness")),
            Err(crate::DeclarationError::Rejected {
                id: "first:sharpness".into(),
                reason: "duplicate enchantment definition".into(),
            })
        );
        assert_eq!(registrar.enchantments.len(), 1);
        assert_eq!(registrar.enchantments[0].definition.id, "first:sharpness");
        assert_eq!(registrar.enchantments[0].mod_id, "first");
    }

    #[test]
    fn enchantment_registration_refuses_the_minecraft_namespace() {
        let mut registrar = PartRegistrar::new("demo");
        assert_eq!(
            registrar.register_enchantment_definition(definition("minecraft:sharpness")),
            Err(crate::DeclarationError::Rejected {
                id: "minecraft:sharpness".into(),
                reason: "the minecraft namespace is reserved for vanilla enchantments".into(),
            })
        );
        assert!(registrar.enchantments.is_empty());
    }

    #[test]
    fn enchantment_registration_refuses_an_invalid_id() {
        let mut registrar = PartRegistrar::new("demo");
        for id in ["demo:", ":sharpness", "demo:Sharpness", "demo:a:b"] {
            assert_eq!(
                registrar.register_enchantment_definition(definition(id)),
                Err(crate::DeclarationError::InvalidId { id: id.into() })
            );
        }
        assert!(registrar.enchantments.is_empty());
    }

    #[test]
    fn enchantment_registration_refuses_invalid_fields() {
        let mut registrar = PartRegistrar::new("demo");
        let mut weight_zero = definition("sharpness");
        weight_zero.weight = 0;
        assert!(matches!(
            registrar.register_enchantment_definition(weight_zero),
            Err(crate::DeclarationError::Rejected { id, reason })
                if id == "demo:sharpness" && reason.contains("weight")
        ));
        let empty_supported = crate::EnchantmentDefinition::new("sharpness");
        assert!(matches!(
            registrar.register_enchantment_definition(empty_supported),
            Err(crate::DeclarationError::Rejected { id, reason })
                if id == "demo:sharpness" && reason.contains("supported_items")
        ));
        assert!(registrar.enchantments.is_empty());
    }
}
