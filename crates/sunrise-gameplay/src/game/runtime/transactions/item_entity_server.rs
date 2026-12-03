//! Server-side item entity transaction journal writers.
use crate::game::ServerGame;
use sunrise_gameplay_common::game::transactions::{After, KeptItemEntity, LevelKey};
use sunrise_items::items::ItemStack;

impl ServerGame<'_> {
    /// Sets an item place's stack. A drained place discards the item on commit.
    pub(in crate::game) fn journal_set_item_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        stack: ItemStack,
    ) -> bool {
        let Some(index) = lp
            .common
            .lv
            .entities
            .dropped
            .iter()
            .position(|item| item.core.id == id)
        else {
            return false;
        };
        let level = LevelKey::of(&lp.common.lv);
        let Some(frame) = self.common.transactions.last_mut() else {
            return self.native_set_item_entity(lp, index, stack);
        };
        if stack.count == 0 {
            frame.queue(level, After::Emptied(id));
        }
        self.journal_replace_item_stack(lp, index, stack);
        true
    }

    /// `ItemEntity.setItem`: set the validated resident slot without the item-place
    /// removal action. An empty stack is discarded by `ItemEntity.tick` instead.
    pub(in crate::game) fn journal_set_item_entity_at(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        stack: Option<ItemStack>,
    ) {
        let stack = stack
            .filter(|stack| &*stack.item != "minecraft:air")
            .unwrap_or_else(|| ItemStack::new("minecraft:air", 0));
        self.journal_replace_item_stack(lp, index, stack);
    }

    fn journal_replace_item_stack(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        stack: ItemStack,
    ) {
        let (item, kept) = self.journal_item_fields(lp, index);
        if let Some(kept) = kept {
            kept.stack
                .get_or_insert_with(|| (item.stack.clone(), item.stack_revision));
        }
        item.stack = stack;
        item.stack_revision = item.stack_revision.wrapping_add(1);
    }

    /// Lend an item in the active level and the first-write journal of its innermost open frame.
    pub(in crate::game) fn journal_item_fields<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        index: usize,
    ) -> (
        &'a mut sunrise_sim::entities::ItemEntity,
        Option<&'a mut KeptItemEntity>,
    ) {
        let level = LevelKey::of(&lp.common.lv);
        let item = &mut lp.common.lv.entities.dropped[index];
        let kept = self
            .common
            .transactions
            .level_mut(level)
            .map(|journal| journal.item_entities.entry(item.core.join).or_default());
        (item, kept)
    }

    pub(in crate::game) fn journal_set_item_pickup_delay(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        ticks: i32,
    ) {
        let (item, kept) = self.journal_item_fields(lp, index);
        if let Some(kept) = kept {
            kept.pickup_delay.get_or_insert(item.pickup_delay);
        }
        item.pickup_delay = ticks;
    }

    pub(in crate::game) fn journal_set_item_target(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        target: Option<[i32; 4]>,
    ) {
        let (item, kept) = self.journal_item_fields(lp, index);
        if let Some(kept) = kept {
            kept.target.get_or_insert(item.target);
        }
        item.target = target;
    }
}
