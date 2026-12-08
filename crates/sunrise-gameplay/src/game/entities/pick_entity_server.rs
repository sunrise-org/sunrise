use crate::game::ServerGame;
use mod_api::EntityId;
use sunrise_gameplay_common::game::pick_entity_common::{
    CrosshairDecision, CrosshairEntityHit, PickKind,
};
use sunrise_sim::store::{classes_generated::kind_spec, family::Family, key::EntityKey};

fn hanging_center((lo, hi): ([f64; 3], [f64; 3])) -> [f64; 3] {
    [
        (lo[0] + hi[0]) * 0.5,
        (lo[1] + hi[1]) * 0.5,
        (lo[2] + hi[2]) * 0.5,
    ]
}

fn knot_position(block: [i32; 3]) -> [f64; 3] {
    let p = sunrise_sim::mobs::leash::knot_state(block).position;
    [p.x, p.y, p.z]
}

fn pick_kind(family: Family) -> Option<PickKind> {
    Some(match family {
        Family::Mob => PickKind::Mob,
        Family::Boat => PickKind::Boat,
        Family::Cart => PickKind::Cart,
        Family::ArmorStand => PickKind::ArmorStand,
        Family::Tnt => PickKind::Tnt,
        Family::Falling => PickKind::Falling,
        Family::Projectile => PickKind::Projectile,
        Family::Trident => PickKind::Trident,
        Family::Rocket => PickKind::Rocket,
        Family::General => PickKind::General,
        Family::Painting => PickKind::Painting,
        Family::ItemFrame => PickKind::ItemFrame,
        Family::Cushion => PickKind::Cushion,
        Family::Knot => PickKind::LocalKnot,
        Family::Crystal => PickKind::Crystal,
        Family::Item => PickKind::Item,
        Family::Orb => PickKind::Orb,
        Family::Dragon => PickKind::Dragon,
        _ => return None,
    })
}

/// Server-only walk of the level store's live entities, in slot order, by pick kind.
pub(in crate::game) fn visit_server_section_members(
    lp: &crate::game::server_side::ServerTurn,
    _game: &crate::game::ServerGame<'_>,
    visit: &mut impl FnMut(PickKind, EntityKey, u32, [f64; 3]),
) {
    let lv = &lp.common.lv;
    for (key, base) in lv.store.iter_live_bases() {
        let Some(family) = kind_spec(base.kind).map(|spec| spec.family) else {
            continue;
        };
        let Some(kind) = pick_kind(family) else {
            continue;
        };
        let at = match family {
            Family::Painting | Family::ItemFrame => {
                let Some(bounds) = lv.store.bounds(key) else {
                    continue;
                };
                hanging_center((
                    bounds.min_position().components(),
                    bounds.max_position().components(),
                ))
            }
            Family::Knot => match lv.bodies.knots.get(key) {
                Some(knot) => knot_position(knot.fence),
                None => continue,
            },
            _ => base.position().components(),
        };
        visit(kind, key, base.id.get(), at);
    }
}

impl ServerGame<'_> {
    /// Authoritative server entity hit from `server_pick_ray_decision`.
    pub fn server_crosshair_entity_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<CrosshairEntityHit> {
        let CrosshairDecision::Entity(hit) = self.server_pick_ray_decision(lp) else {
            return None;
        };
        let id = hit.id as i32;
        let pickable = sunrise_gameplay_common::game::pick_entity_common::has_pick_result(
            self.level_entity(lp, id),
        );
        let suggest_uuid = !EntityId::new(hit.id).is_some_and(|id| {
            lp.common
                .lv
                .store
                .dragon_parts()
                .iter()
                .any(|part| part.part_id == id)
        });
        Some(CrosshairEntityHit {
            id,
            distance: hit.distance_sq.sqrt(),
            point: hit.point,
            pickable,
            suggest_uuid,
        })
    }

    /// The fence of a natural knot or an explicitly summoned/loaded leash knot.
    pub(in crate::game) fn server_pick_knot_fence(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<[i32; 3]> {
        self.natural_knot(lp, id).or_else(|| {
            let lv = &lp.common.lv;
            let key = lv.store.by_id(EntityId::new(id)?)?.entity_key()?;
            lv.bodies
                .others
                .get(key)
                .filter(|other| other.knot_check.is_some())?;
            if self.level_entity(lp, id as i32) != Some(super::commands::Target::Other(id)) {
                return None;
            }
            let block =
                sunrise_core::position::BlockPos::containing(lv.store.base(key)?.position());
            Some([block.x, block.y, block.z])
        })
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
