use crate::game::ServerGame;
use crate::game::server_side::lan_entities::advance_entity_id_counter;
use sunrise_core::geometry::Vec3;
use sunrise_core::random::{EntityRandom, LegacyRandom};
use sunrise_gameplay_common::game::spill_common as spill;
use sunrise_items::items::ItemStack;
use sunrise_sim::entities::ItemEntity;
use sunrise_sim::store::base::{DEFAULT_MAX_AIR, EntityBase};
use sunrise_sim::store::cold::ColdBase;
use sunrise_sim::store::entity_store::FamilyBody;

impl ServerGame<'_> {
    /// `new ItemEntity(..)`: the item at the end of `dropped`, not yet joined
    /// (`join_item_entity`). Returns its motion.
    pub fn push_item_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        stack: ItemStack,
        position: [f64; 3],
        velocity: Option<[f64; 3]>,
        pickup_delay: i32,
        random: Option<spill::ItemRandom>,
    ) -> [f64; 3] {
        let random = random.unwrap_or_else(|| spill::prepare_item_random(velocity));
        advance_entity_id_counter(&mut self.server.next_entity);
        let p = Vec3::new(position[0], position[1], position[2]);
        let velocity = velocity.unwrap_or(random.velocity);
        let mut base = EntityBase::new(
            mod_api::EntityId::new(self.server.next_entity)
                .expect("the id counter mints non-zero ids"),
            mod_api::__private::entity_types::ITEM,
            random.uuid,
            p,
            DEFAULT_MAX_AIR,
        );
        base.velocity = Vec3::new(velocity[0], velocity[1], velocity[2]);
        base.yaw = random.yaw;
        let mut item = ItemEntity::new(stack, p, random.bob);
        item.pickup_delay = pickup_delay;
        let item = random.state.apply(item);
        let bounds = item.bounds_at(p);
        // PersistentEntitySectionManager.addEntityUuid: addFreshEntity refuses an item whose UUID the level already holds.
        if lp.common.lv.store.by_uuid(base.uuid_u128()).is_some() {
            log::warn!(
                "UUID of added entity already exists: {}",
                self.server.next_entity
            );
            return velocity;
        }
        let key = crate::game::server_side::entity_io::admit_loaded_body(
            self,
            lp,
            base,
            ColdBase::with_random(EntityRandom::own(LegacyRandom::from(random.own))),
            bounds,
            FamilyBody::for_kind(mod_api::__private::entity_types::ITEM),
            &[],
            true,
            move |bodies, key| {
                bodies.items.insert(key, item);
            },
        )
        .expect("a new item's id and UUID are free in its pinned level");
        self.sync_item_slots(lp, key, true);
        self.wake_hoppers_near_dropped_item(lp, self.server.next_entity);
        velocity
    }
}
