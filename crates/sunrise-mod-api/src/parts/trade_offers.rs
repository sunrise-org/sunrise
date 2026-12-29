//! Validation for villager trade offers mods register by profession and level.
use super::*;
use crate::{DeclarationError, ItemStack, MerchantOffer};

impl TradeOffersRegistrar for PartRegistrar {
    fn add_trade_offer(
        &mut self,
        profession: &str,
        level: i32,
        offer: MerchantOffer,
    ) -> Result<(), DeclarationError> {
        let profession = qualified(self.mod_id, profession);
        let result = (|| {
            if mod_vocab::__private::parts_installation::parts_installed()
                && !REGISTERING_KEYS.with_borrow(Option::is_some)
            {
                return Err(DeclarationError::RegistrationClosed {
                    id: profession.clone(),
                });
            }
            let side = mod_vocab::__private::parts_installation::loaded_mods()
                .get(self.mod_id)
                .map(|package| package.side());
            if side == Some(crate::Side::Client) {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: "client-only packages cannot register trade offers".into(),
                });
            }
            if crate::Identifier::parse_namespaced(&profession).is_none() {
                return Err(DeclarationError::InvalidId {
                    id: profession.clone(),
                });
            }
            if !(1..=5).contains(&level) {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: format!("level {level} is outside 1..=5"),
                });
            }
            if let Some(reason) = invalid_stack_reason(&offer.base_cost_a.stack) {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: format!("base_cost_a {reason}"),
                });
            }
            if let Some(cost_b) = &offer.cost_b
                && let Some(reason) = invalid_stack_reason(&cost_b.stack)
            {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: format!("cost_b {reason}"),
                });
            }
            if let Some(reason) = invalid_stack_reason(&offer.result) {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: format!("result {reason}"),
                });
            }
            if offer.max_uses < 1 {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: format!("max_uses {} is less than 1", offer.max_uses),
                });
            }
            if offer.xp < 0 {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: format!("xp {} is negative", offer.xp),
                });
            }
            if !offer.price_multiplier.is_finite() || offer.price_multiplier < 0.0 {
                return Err(DeclarationError::Rejected {
                    id: profession.clone(),
                    reason: "price_multiplier is non-finite or negative".into(),
                });
            }
            self.trade_offers.push(TradeOfferDeclaration {
                mod_id: self.mod_id.to_owned(),
                profession,
                level,
                offer,
            });
            Ok(())
        })();
        result.inspect_err(|error| {
            self.refused
                .push(format!("mod {} trade offer refused: {error}", self.mod_id));
        })
    }
}

fn invalid_stack_reason(stack: &ItemStack) -> Option<&'static str> {
    if stack.count() < 1 {
        return Some("has a non-positive count");
    }
    match mod_vocab::__private::item_key_id(stack.item()) {
        Some("minecraft:air") | None => Some("is empty or air"),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hooks, ModEntry, RegistrationContext};

    fn resolve_trade_items() {
        // Resolve item keys without freezing Parts, so PartRegistrar unit tests
        // can still declare during the open registration epoch.
        mod_vocab::__private::resolve_items([
            "minecraft:air",
            "minecraft:emerald",
            "minecraft:bread",
            "minecraft:wheat",
        ])
        .unwrap();
    }

    fn stack(item: &str, count: u32) -> ItemStack {
        resolve_trade_items();
        ItemStack::new(mod_vocab::__private::item_key(item).unwrap(), count).unwrap()
    }

    fn offer() -> MerchantOffer {
        MerchantOffer::new(
            ItemCost::new(stack("minecraft:emerald", 1)),
            None,
            stack("minecraft:bread", 6),
            16,
            1,
            0.05,
        )
    }

    #[test]
    fn trade_offer_registration_reads_back_in_order() {
        resolve_trade_items();
        let mut registrar = PartRegistrar::new("bakery");
        registrar.add_trade_offer("farmer", 1, offer()).unwrap();
        registrar
            .add_trade_offer("minecraft:farmer", 1, offer())
            .unwrap();
        assert_eq!(registrar.trade_offers.len(), 2);
        assert_eq!(registrar.trade_offers[0].mod_id, "bakery");
        assert_eq!(registrar.trade_offers[0].profession, "bakery:farmer");
        assert_eq!(registrar.trade_offers[1].profession, "minecraft:farmer");
        assert_eq!(registrar.trade_offers[0].level, 1);
        assert_eq!(registrar.trade_offers[0].offer.max_uses, 16);
        assert_eq!(registrar.trade_offers[0].offer.xp, 1);
        assert_eq!(registrar.trade_offers[0].offer.price_multiplier, 0.05);
        assert!(registrar.refused.is_empty());
    }

    #[test]
    fn trade_offer_registration_refuses_invalid_declarations() {
        resolve_trade_items();
        let mut registrar = PartRegistrar::new("bakery");
        assert_eq!(
            registrar.add_trade_offer("Not An Id", 1, offer()),
            Err(DeclarationError::InvalidId {
                id: "bakery:Not An Id".into()
            })
        );
        assert_eq!(
            registrar.add_trade_offer("minecraft:farmer", 0, offer()),
            Err(DeclarationError::Rejected {
                id: "minecraft:farmer".into(),
                reason: "level 0 is outside 1..=5".into(),
            })
        );
        assert_eq!(
            registrar.add_trade_offer("minecraft:farmer", 6, offer()),
            Err(DeclarationError::Rejected {
                id: "minecraft:farmer".into(),
                reason: "level 6 is outside 1..=5".into(),
            })
        );
        let air = MerchantOffer::new(
            ItemCost::new(stack("minecraft:air", 1)),
            None,
            stack("minecraft:bread", 6),
            16,
            1,
            0.05,
        );
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, air),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("base_cost_a")
        ));
        let air_result = MerchantOffer::new(
            ItemCost::new(stack("minecraft:emerald", 1)),
            None,
            stack("minecraft:air", 1),
            16,
            1,
            0.05,
        );
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, air_result),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("result")
        ));
        let air_b = MerchantOffer::new(
            ItemCost::new(stack("minecraft:emerald", 1)),
            Some(ItemCost::new(stack("minecraft:air", 1))),
            stack("minecraft:bread", 6),
            16,
            1,
            0.05,
        );
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, air_b),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("cost_b")
        ));
        let mut bad_uses = offer();
        bad_uses.max_uses = 0;
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, bad_uses),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("max_uses")
        ));
        let mut bad_xp = offer();
        bad_xp.xp = -1;
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, bad_xp),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("xp")
        ));
        let mut nan = offer();
        nan.price_multiplier = f32::NAN;
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, nan),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("price_multiplier")
        ));
        let mut neg = offer();
        neg.price_multiplier = -0.1;
        assert!(matches!(
            registrar.add_trade_offer("minecraft:farmer", 1, neg),
            Err(DeclarationError::Rejected { reason, .. }) if reason.contains("price_multiplier")
        ));
        assert!(registrar.trade_offers.is_empty());
        assert!(
            registrar
                .refused
                .iter()
                .all(|refusal| refusal.contains("mod bakery"))
        );
    }

    #[test]
    fn ignored_trade_offer_refusal_still_refuses_installation() {
        struct Bad;
        #[mod_api::__subscriptions]
        impl Hooks for Bad {
            fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
                let mut bad = MerchantOffer::new(
                    ItemCost::new(
                        ItemStack::new(
                            mod_vocab::__private::item_key("minecraft:emerald").unwrap(),
                            1,
                        )
                        .unwrap(),
                    ),
                    None,
                    ItemStack::new(
                        mod_vocab::__private::item_key("minecraft:bread").unwrap(),
                        6,
                    )
                    .unwrap(),
                    16,
                    1,
                    0.05,
                );
                bad.max_uses = 0;
                let _ = r.add_trade_offer("minecraft:farmer", 1, bad);
            }
        }
        resolve_trade_items();
        let refused =
            crate::parts::tests::install_parts_fixture(&[ModEntry::new("bad", Box::new(Bad))]);
        assert!(refused.is_err());
        assert!(mod_vocab::__private::trade_offer_declarations().is_empty());
    }

    #[test]
    fn two_mods_compose_offers_for_the_same_profession_and_level() {
        struct Offers(&'static str);
        #[mod_api::__subscriptions]
        impl Hooks for Offers {
            fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
                let offer = MerchantOffer::new(
                    ItemCost::new(
                        ItemStack::new(
                            mod_vocab::__private::item_key("minecraft:emerald").unwrap(),
                            1,
                        )
                        .unwrap(),
                    ),
                    None,
                    ItemStack::new(mod_vocab::__private::item_key(self.0).unwrap(), 6).unwrap(),
                    16,
                    1,
                    0.05,
                );
                r.add_trade_offer("minecraft:farmer", 1, offer.clone())
                    .unwrap();
                r.add_trade_offer("minecraft:farmer", 1, offer).unwrap();
            }
        }
        resolve_trade_items();
        crate::parts::tests::install_parts_fixture(&[
            ModEntry::new("alpha", Box::new(Offers("minecraft:bread"))),
            ModEntry::new("zeta", Box::new(Offers("minecraft:wheat"))),
        ])
        .unwrap();
        let declared = mod_vocab::__private::trade_offer_declarations();
        assert_eq!(declared.len(), 4);
        assert_eq!(declared[0].mod_id, "alpha");
        assert_eq!(declared[1].mod_id, "alpha");
        assert_eq!(declared[2].mod_id, "zeta");
        assert_eq!(declared[3].mod_id, "zeta");
        assert!(
            declared
                .iter()
                .all(|row| row.profession == "minecraft:farmer")
        );
        assert!(declared.iter().all(|row| row.level == 1));
    }

    #[test]
    fn late_trade_offer_registration_refuses() {
        resolve_trade_items();
        crate::parts::tests::install_parts_fixture(&[]).unwrap();
        resolve_trade_items();
        let mut registrar = PartRegistrar::new("late");
        assert_eq!(
            registrar.add_trade_offer("minecraft:farmer", 1, offer()),
            Err(DeclarationError::RegistrationClosed {
                id: "minecraft:farmer".into()
            })
        );
        assert!(registrar.trade_offers.is_empty());
        assert!(
            registrar
                .refused
                .iter()
                .any(|refusal| refusal.contains("mod late"))
        );
    }

    #[test]
    fn client_only_package_cannot_register_trade_offers() {
        resolve_trade_items();
        let packages = [crate::PackageInfo::new(
            "clientmod".to_owned(),
            "1".to_owned(),
            crate::PackageKind::Code,
            crate::Side::Client,
            vec!["clientmod".to_owned()],
            vec![],
        )];
        crate::load_state::with_test_package_inventory(packages.to_vec(), || {
            let mut registrar = PartRegistrar::new("clientmod");
            assert_eq!(
                registrar.add_trade_offer("minecraft:farmer", 1, offer()),
                Err(DeclarationError::Rejected {
                    id: "minecraft:farmer".into(),
                    reason: "client-only packages cannot register trade offers".into(),
                })
            );
        });
    }

    #[test]
    fn server_package_can_register_trade_offers() {
        resolve_trade_items();
        let packages = [crate::PackageInfo::new(
            "servermod".to_owned(),
            "1".to_owned(),
            crate::PackageKind::Code,
            crate::Side::Server,
            vec!["servermod".to_owned()],
            vec![],
        )];
        crate::load_state::with_test_package_inventory(packages.to_vec(), || {
            let mut registrar = PartRegistrar::new("servermod");
            registrar
                .add_trade_offer("minecraft:farmer", 1, offer())
                .unwrap();
            assert_eq!(registrar.trade_offers.len(), 1);
        });
    }
}
