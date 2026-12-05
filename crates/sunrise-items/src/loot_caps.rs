//! Items-owned K-P1 capabilities: the item side of a loot roll, its registry rows and the sequence pool.
use crate::items::{ItemStack, Items};
use crate::loot_candidate::LootCandidate;
use crate::random_sequences::RandomSequences;
use std::sync::Arc;
use sunrise_core::identifier::Identifier;
use sunrise_game_data::tags::TagGeneration;
use sunrise_world::loot::LootStackEditAccess;
use sunrise_world::loot::access::{LootItems, LootRegistries, LootRootModifier, LootSequences};
use sunrise_world::loot::roll_random::RollRandom;
use sunrise_world::rows::{ItemRow, RegistryRows, RowRegistry};

/// Item rows and ids of one registry generation: rows and tags through its `TagGeneration`, ids by row.
pub struct ItemRegistries<'g> {
    generation: &'g TagGeneration,
    ids: Box<[Option<Identifier>]>,
}

impl<'g> ItemRegistries<'g> {
    /// `item_ids` are the ids the generation was bound with; an id the generation holds no row for is skipped.
    pub fn bind(generation: &'g TagGeneration, item_ids: &[Identifier]) -> Self {
        let mut ids: Vec<Option<Identifier>> = Vec::new();
        for id in item_ids {
            let Some(row) = generation.rows().row(RowRegistry::ITEM, id.as_str()) else {
                continue;
            };
            let slot = row as usize;
            if ids.len() <= slot {
                ids.resize(slot + 1, None);
            }
            ids[slot] = Some(id.clone());
        }
        Self {
            generation,
            ids: ids.into(),
        }
    }
}

impl RegistryRows for ItemRegistries<'_> {
    fn row(&self, registry: RowRegistry, id: &Identifier) -> Option<u32> {
        RegistryRows::row(self.generation, registry, id)
    }

    fn has_tag(&self, registry: RowRegistry, tag: &Identifier, row: u32) -> bool {
        RegistryRows::has_tag(self.generation, registry, tag, row)
    }
}

impl LootRegistries for ItemRegistries<'_> {
    fn item_id(&self, row: ItemRow) -> Option<&Identifier> {
        self.ids.get(row.0 as usize)?.as_ref()
    }

    fn id_of(&self, registry: RowRegistry, row: u32) -> Option<&Identifier> {
        (registry == RowRegistry::ITEM)
            .then(|| self.item_id(ItemRow(row)))
            .flatten()
    }
}

/// `LootItems` over live item stacks: candidates keep their resident `ItemStack` and pending edits.
pub struct ItemCaps<'a> {
    items: &'a Items,
    registries: &'a dyn LootRegistries,
    root_modifiers: Vec<Arc<dyn LootRootModifier<ItemCaps<'a>>>>,
}

impl<'a> ItemCaps<'a> {
    pub fn new(items: &'a Items, registries: &'a dyn LootRegistries) -> Self {
        Self {
            items,
            registries,
            root_modifiers: Vec::new(),
        }
    }

    /// The installed root modifiers in application order.
    #[must_use]
    pub fn with_root_modifiers(
        mut self,
        root_modifiers: Vec<Arc<dyn LootRootModifier<ItemCaps<'a>>>>,
    ) -> Self {
        self.root_modifiers = root_modifiers;
        self
    }
}

impl<'a> LootItems for ItemCaps<'a> {
    type Stack = ItemStack;
    type Candidate = LootCandidate;

    fn registries(&self) -> &dyn LootRegistries {
        self.registries
    }

    fn candidate(&self, item: ItemRow, count: i32) -> LootCandidate {
        let id = self
            .registries
            .item_id(item)
            .expect("a loot item row comes from the bound registry generation");
        LootCandidate::from_item(id.as_str(), count)
    }

    fn from_stack(&self, stack: ItemStack) -> LootCandidate {
        LootCandidate::from_stack(stack)
    }

    fn edit<'c>(&self, c: &'c mut LootCandidate) -> &'c mut dyn LootStackEditAccess {
        c
    }

    fn max_stack(&self, c: &LootCandidate) -> i32 {
        c.max_stack_view(self.items)
    }

    fn split(&self, c: LootCandidate, at: i32) -> (LootCandidate, LootCandidate) {
        c.split_at(at)
    }

    fn into_stack(&self, c: LootCandidate) -> ItemStack {
        c.into_item_stack(self.items)
    }

    fn root_modifiers(&self) -> &[Arc<dyn LootRootModifier<ItemCaps<'a>>>] {
        &self.root_modifiers
    }
}

/// `LootSequences` over the world's `RandomSequences`: a draw on a sequence marks the saved data as vanilla's wrapper does.
pub struct SequencePool<'a> {
    sequences: &'a mut RandomSequences,
    world_seed: i64,
}

impl<'a> SequencePool<'a> {
    pub fn new(sequences: &'a mut RandomSequences, world_seed: i64) -> Self {
        Self {
            sequences,
            world_seed,
        }
    }
}

impl LootSequences for SequencePool<'_> {
    fn sequence(&mut self, id: &Identifier) -> &mut dyn RollRandom {
        self.sequences.get(id.as_str(), self.world_seed)
    }
}
