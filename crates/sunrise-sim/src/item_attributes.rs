//! The attribute modifiers an item stack grants (`ItemStack.getAttributeModifiers`):
//! the stack's own `minecraft:attribute_modifiers` or its item's
//! (`ItemStack::default_attribute_modifiers`), then the mods' answer to
//! `item_attribute_modifier` (`ItemAttributeModifierEvent`). Every reader of a
//! stack's modifiers goes through here.
use mod_api::{
    AttributeModifier, AttributeOperation, EquipmentSlot, EquipmentSlotGroup, Identifier,
    ItemAttributeModifier, NamedSlotGroup,
};
use std::borrow::Cow;
use sunrise_items::item_data::ModifierRow;
use sunrise_items::items::{ItemStack, Items};

/// The modifiers `stack` grants, with its item's from `items`.
pub fn attribute_modifiers<'a>(stack: &ItemStack, items: &'a Items) -> Cow<'a, [ModifierRow]> {
    modified(stack, stack.default_attribute_modifiers(items))
}

/// `attribute_modifiers` with the item's list given: `default`.
pub fn attribute_modifiers_or<'a>(
    stack: &ItemStack,
    default: &'a [ModifierRow],
) -> Cow<'a, [ModifierRow]> {
    modified(stack, stack.default_attribute_modifiers_or(default))
}

/// `rows` as the mods leave them. With no mod listening, or none changing
/// them, `rows` comes back as it was: borrowed, with nothing allocated for
/// a stack that has no list of its own.
fn modified<'a>(stack: &ItemStack, rows: Cow<'a, [ModifierRow]>) -> Cow<'a, [ModifierRow]> {
    if !mod_api::__private::listened(mod_api::HookId::ItemAttributeModifier) {
        return rows;
    }
    // A row the API can't name (an unknown operation or slot group, a bad
    // id) is kept as it is, ahead of the rest.
    let mut kept = Vec::new();
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows.iter() {
        match entry(row) {
            Some(entry) => entries.push(entry),
            None => kept.push(row.clone()),
        }
    }
    let mut modifiers = mod_api::__private::game::item_attribute_modifiers(entries);
    crate::native_stack_hooks::attributes(stack, &mut modifiers);
    match mod_api::__private::game::changed_item_attribute_modifiers(modifiers) {
        Some(entries) => {
            kept.extend(entries.iter().map(row));
            Cow::Owned(kept)
        }
        None => rows,
    }
}

const SLOT_GROUPS: [(&str, EquipmentSlotGroup); 11] = [
    ("any", EquipmentSlotGroup::Any),
    ("mainhand", EquipmentSlotGroup::MainHand),
    ("offhand", EquipmentSlotGroup::OffHand),
    ("hand", EquipmentSlotGroup::Hand),
    ("feet", EquipmentSlotGroup::Feet),
    ("legs", EquipmentSlotGroup::Legs),
    ("chest", EquipmentSlotGroup::Chest),
    ("head", EquipmentSlotGroup::Head),
    ("armor", EquipmentSlotGroup::Armor),
    ("body", EquipmentSlotGroup::Body),
    ("saddle", EquipmentSlotGroup::Saddle),
];

const SLOT_NAMES: [(&str, EquipmentSlot); 8] = [
    ("mainhand", EquipmentSlot::MainHand),
    ("offhand", EquipmentSlot::OffHand),
    ("feet", EquipmentSlot::Feet),
    ("legs", EquipmentSlot::Legs),
    ("chest", EquipmentSlot::Chest),
    ("head", EquipmentSlot::Head),
    ("body", EquipmentSlot::Body),
    ("saddle", EquipmentSlot::Saddle),
];

fn entry(row: &ModifierRow) -> Option<ItemAttributeModifier> {
    let operation = match row.operation.as_str() {
        "add_value" => AttributeOperation::AddValue,
        "add_multiplied_base" => AttributeOperation::AddMultipliedBase,
        "add_multiplied_total" => AttributeOperation::AddMultipliedTotal,
        _ => return None,
    };
    // Named coverage is hook-local: a stored named row stays kept and inert.
    let slot = match SLOT_GROUPS.iter().find(|(name, _)| *name == row.slot) {
        Some((_, group)) => group.clone(),
        None => EquipmentSlotGroup::Named(NamedSlotGroup::with_coverage(
            Identifier::parse(&row.slot).ok()?,
            Some(
                row.slots
                    .as_ref()?
                    .iter()
                    .filter_map(|name| {
                        SLOT_NAMES
                            .iter()
                            .find(|(slot, _)| slot == name)
                            .map(|(_, slot)| *slot)
                    })
                    .collect(),
            ),
        )),
    };
    let modifier = AttributeModifier::new(Identifier::parse(&row.id).ok()?, row.amount, operation);
    Some(ItemAttributeModifier::new(
        Identifier::parse(&row.attribute).ok()?,
        modifier,
        slot,
    ))
}

fn row(entry: &ItemAttributeModifier) -> ModifierRow {
    let operation = match entry.modifier.operation {
        AttributeOperation::AddValue => "add_value",
        AttributeOperation::AddMultipliedBase => "add_multiplied_base",
        AttributeOperation::AddMultipliedTotal => "add_multiplied_total",
        _ => unreachable!("AttributeOperation: unhandled variant"),
    };
    let (slot, slots): (String, Option<Vec<String>>) = match &entry.slot {
        EquipmentSlotGroup::Named(group) => (
            group.name.to_string(),
            Some(match &group.slots {
                Some(slots) => slots
                    .iter()
                    .filter_map(|slot| {
                        SLOT_NAMES
                            .iter()
                            .find(|(_, s)| s == slot)
                            .map(|(name, _)| (*name).to_owned())
                    })
                    .collect(),
                None => SLOT_NAMES
                    .iter()
                    .map(|(name, _)| (*name).to_owned())
                    .collect(),
            }),
        ),
        group => match SLOT_GROUPS.iter().find(|(_, g)| g == group) {
            Some((name, _)) => ((*name).to_owned(), None),
            None => unreachable!("EquipmentSlotGroup: unhandled variant"),
        },
    };
    ModifierRow::new(
        &entry.attribute.to_string(),
        &entry.modifier.id.to_string(),
        entry.modifier.amount,
        operation,
        &slot,
    )
    .with_slots(slots)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every slot group and operation the API names reads back as the row it
    /// came from.
    #[test]
    fn rows_and_entries_name_the_same_modifier() {
        for (slot, _) in SLOT_GROUPS {
            for operation in ["add_value", "add_multiplied_base", "add_multiplied_total"] {
                let source = ModifierRow::new("minecraft:luck", "test:charm", 0.5, operation, slot);
                assert_eq!(row(&entry(&source).unwrap()), source);
            }
        }
        let named = ModifierRow::new(
            "minecraft:luck",
            "test:charm",
            0.5,
            "add_value",
            "curios:ring",
        )
        .with_slots(Some(vec!["offhand".to_owned()]));
        let named_entry = entry(&named).unwrap();
        assert_eq!(
            named_entry.slot,
            EquipmentSlotGroup::Named(NamedSlotGroup::with_coverage(
                Identifier::parse("curios:ring").unwrap(),
                Some(vec![EquipmentSlot::OffHand]),
            ))
        );
        assert_eq!(row(&named_entry), named);
        let stored = ModifierRow::new(
            "minecraft:luck",
            "test:charm",
            0.5,
            "add_value",
            "curios:ring",
        );
        assert!(entry(&stored).is_none());
        assert!(!stored.covers_slot("offhand"));
        let uncovered = row(&ItemAttributeModifier::new(
            Identifier::parse("minecraft:luck").unwrap(),
            AttributeModifier::new(
                Identifier::parse("test:charm").unwrap(),
                0.5,
                AttributeOperation::AddValue,
            ),
            EquipmentSlotGroup::Named(NamedSlotGroup::uncovered(
                Identifier::parse("curios:ring").unwrap(),
            )),
        ));
        assert!(uncovered.covers_slot("chest"));
        let unparseable = ModifierRow::new("minecraft:luck", "test:charm", 0.5, "add_value", "");
        assert!(entry(&unparseable).is_none());
    }
}
