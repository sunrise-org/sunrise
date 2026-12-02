use crate::game::ServerGame;
use sunrise_core::bounding_box::BoundingBox;
use sunrise_gameplay::test_entities::{Aabb, intersects, standing};

impl ServerGame<'_> {
    /// `level.getEntitiesOfClass(Entity.class, bounds, mob -> !(mob instanceof
    /// Player)).forEach(Entity::discard)`: every entity but a player whose box
    /// meets `bounds` is removed without dying or dropping anything.
    pub(in crate::game) fn discard_entities_in(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        bounds: Aabb,
    ) {
        let at = |v: sunrise_core::geometry::Vec3| [v.x, v.y, v.z];
        for m in &mut lp.common.lv.entities.mobs {
            if !m.removed
                && intersects(
                    standing(
                        at(m.core.position),
                        f64::from(m.width()),
                        f64::from(m.height()),
                    ),
                    bounds,
                )
            {
                m.removed = true;
            }
        }
        // EntityType.ITEM and EXPERIENCE_ORB.
        lp.common
            .lv
            .entities
            .dropped
            .retain(|i| !intersects(standing(at(i.core.position), 0.25, 0.25), bounds));
        lp.common
            .lv
            .entities
            .orbs
            .retain(|o| !intersects(standing(at(o.core.position), 0.5, 0.5), bounds));
        lp.common
            .lv
            .entities
            .projectiles
            .retain(|p| !intersects(standing(at(p.core.position), 0.5, 0.5), bounds));
        lp.common.lv.entities.armor_stands.retain(|a| {
            // ArmorStand.getDimensions: a marker has none, a small one is
            // half scale.
            let (w, h) = match (a.marker, a.small) {
                (true, _) => (0.0, 0.0),
                (_, true) => (0.25, 0.9875),
                _ => (0.5, 1.975),
            };
            !intersects(standing(at(a.core.position), w, h), bounds)
        });
        lp.common
            .lv
            .entities
            .item_frames
            .retain(|f| !intersects(f.bounds(), bounds));
        lp.common
            .lv
            .entities
            .paintings
            .retain(|p| !intersects(p.bounds(), bounds));
        let (boat_w, boat_h) = (
            sunrise_gameplay_common::game::boats_common::WIDTH,
            sunrise_gameplay_common::game::boats_common::HEIGHT,
        );
        let gone: Vec<u32> = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .filter(|b| intersects(standing(at(b.core.position), boat_w, boat_h), bounds))
            .map(|b| b.core.id)
            .collect();
        for id in gone {
            if let Some(i) = lp
                .common
                .lv
                .entities
                .boats
                .iter()
                .position(|b| b.core.id == id)
            {
                let b = lp.common.lv.entities.boats.remove(i);
                self.boat_removed(lp, &b);
            }
        }
        let (cart_w, cart_h) = (super::minecarts::WIDTH, super::minecarts::HEIGHT);
        lp.common
            .lv
            .entities
            .carts
            .retain(|c| !intersects(standing(at(c.core.position), cart_w, cart_h), bounds));
        // EntityType.END_CRYSTAL is 2 by 2.
        lp.common
            .lv
            .entities
            .crystals
            .retain(|c| !intersects(standing(at(c.position), 2.0, 2.0), bounds));
        // Entities Sunrise does not simulate have no box of their own: the
        // position decides.
        lp.lv.others.0.retain(|o| {
            let p = at(o.position);
            !(0..3).all(|i| p[i] >= bounds.0[i] && p[i] < bounds.1[i])
        });
    }

    /// `ServerLevel.setChunkForced(x, z, true)` for the chunks of `area`
    /// (`TestInstanceBlockEntity.forceLoadChunks`).
    pub(in crate::game) fn force_load_test_chunks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        area: &BoundingBox,
    ) {
        let (x0, x1) = (area.min[0] >> 4, area.max[0] >> 4);
        let (z0, z1) = (area.min[2] >> 4, area.max[2] >> 4);
        lp.lv
            .streaming
            .set_forced_area((x0, z0), (x1, z1), true, |_, _, _| {});
    }
}
