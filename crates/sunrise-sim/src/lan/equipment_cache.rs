//! The converted equipment of one guest. A slot keeps the stack it was converted from; the
//! stack is converted again only when the slot holds a different one, compared in full.

use crate::items::ItemStack;
use sunrise_protocol::item::Stack;

/// Equipment slots: hands, armor feet..head, body and saddle.
pub const SLOTS: usize = 8;

/// EquipmentSlot ordinal is its wire slot.
const WIRE_SLOTS: [u8; SLOTS] = [0, 1, 2, 3, 4, 5, 6, 7];

#[derive(Default)]
struct Slot {
    source: Option<ItemStack>,
    converted: Option<Stack>,
}

#[derive(Default)]
pub struct EquipmentCache {
    slots: [Slot; SLOTS],
}

impl EquipmentCache {
    /// Whether `source` differs from the stack slot `index` was last converted from.
    pub fn is_stale(&self, index: usize, source: Option<&ItemStack>) -> bool {
        self.slots[index].source.as_ref() != source
    }

    /// Records the stack slot `index` was converted from, and the conversion.
    pub fn store(&mut self, index: usize, source: Option<ItemStack>, converted: Option<Stack>) {
        self.slots[index] = Slot { source, converted };
    }

    /// `(wire slot, stack)` in wire order for each occupied equipment slot, including slots whose conversion returned `None`.
    pub fn iter_equipment(&self) -> impl Iterator<Item = (u8, Option<Stack>)> + '_ {
        WIRE_SLOTS
            .iter()
            .zip(&self.slots)
            .filter(|(_, slot)| slot.source.is_some())
            .map(|(&wire, slot)| (wire, slot.converted.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iter_equipment_preserves_wire_order_and_none_conversions() {
        let mut cache = EquipmentCache::default();
        let stack = Stack::new(1, 1);
        cache.store(5, Some(ItemStack::new("minecraft:iron_helmet", 1)), None);
        cache.store(
            0,
            Some(ItemStack::new("minecraft:stone", 1)),
            Some(stack.clone()),
        );
        let mut out = Vec::new();
        out.extend(cache.iter_equipment());
        assert_eq!(out, vec![(0, Some(stack)), (5, None)]);
    }
}
