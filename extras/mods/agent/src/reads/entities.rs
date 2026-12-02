//! What is around the player: `looking-at` (the crosshair target), `entities` (mobs, dropped
//! items and orbs near the player) and `effects` (the player's status effects).
use super::item_json::stack_value;
use crate::world::{block_json, distance};
use mod_api::{
    BlockFace, ClientHost, ClipBlock, ClipFluid, ClipOutcome, CollisionContext, EntityRef, LevelRef,
};
use serde_json::{Value, json};
use std::ops::ControlFlow;

/// The six faces by name, as the replies and the commands that take a face name them.
pub const FACES: [(&str, [i32; 3]); 6] = [
    ("down", [0, -1, 0]),
    ("up", [0, 1, 0]),
    ("north", [0, 0, -1]),
    ("south", [0, 0, 1]),
    ("west", [-1, 0, 0]),
    ("east", [1, 0, 0]),
];

/// The name of the face with normal `face`; `?` for none.
pub fn face_name(face: [i32; 3]) -> &'static str {
    FACES
        .iter()
        .find(|(_, d)| *d == face)
        .map_or("?", |(n, _)| n)
}

/// `id` with `minecraft:` in front when it names no namespace.
fn namespaced(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

/// The entity's type id (`minecraft:zombie`).
/// Whether a client-tracked entity is a mob as the engine counted them: living, and neither a
/// player nor an armor stand. `MobsHost::mob` rejects every entity on a client, so the living
/// read (which answers there from what the server synced) stands in for it.
pub(crate) fn is_mob(host: &dyn ClientHost, entity: EntityRef) -> bool {
    host.living(entity).is_some()
        && !matches!(
            type_id(host, entity).as_str(),
            "minecraft:player" | "minecraft:armor_stand"
        )
}

fn type_id(host: &dyn ClientHost, entity: EntityRef) -> String {
    entity
        .kind(host)
        .and_then(|kind| kind.id(host))
        .map(|id| id.as_str().to_owned())
        .unwrap_or_default()
}

/// Every entity this client tracks around `center`: the columns it loads (the view distance in
/// chunks, as the options set it, each way), over the level's build height.
fn visit_loaded(
    host: &dyn ClientHost,
    level: LevelRef,
    center: [f64; 3],
    mut visit: impl FnMut(EntityRef),
) {
    let Some((min_y, height)) = level.height(host) else {
        return;
    };
    let across = f64::from(host.graphics_options().render_distance) * 16.0;
    let _ = level.visit_entities_in(
        host,
        [center[0] - across, f64::from(min_y), center[2] - across],
        [
            center[0] + across,
            f64::from(min_y) + f64::from(height),
            center[2] + across,
        ],
        &mut |entity| {
            visit(entity);
            ControlFlow::Continue(())
        },
    );
}

/// `Entity.calculateViewVector`: the unit vector a `yaw`, `pitch` (degrees) view looks along.
pub fn view_vector(yaw: f32, pitch: f32) -> [f64; 3] {
    let pitch = f64::from(pitch).to_radians();
    let yaw = -f64::from(yaw).to_radians();
    let (h, i) = (yaw.cos(), yaw.sin());
    let (j, k) = (pitch.cos(), pitch.sin());
    [i * j, -k, h * j]
}

/// A clip's face by name.
fn block_face_name(face: BlockFace) -> &'static str {
    match face {
        BlockFace::Down => "down",
        BlockFace::Up => "up",
        BlockFace::North => "north",
        BlockFace::South => "south",
        BlockFace::West => "west",
        BlockFace::East => "east",
        // non_exhaustive: no other face exists today.
        _ => "?",
    }
}

/// The block or entity under the crosshair: the block a ray from the eye meets within the
/// player's block reach (`block_interaction_range`, the outline shapes, no fluids), and the
/// nearest mob along the view within the entity reach (`entity_interaction_range`), each with
/// how far it is; `kind` names the nearer.
pub fn looking_at(host: &dyn ClientHost) -> Value {
    let Some(player) = host.local_player() else {
        return Value::Null;
    };
    let me = player.entity();
    let (Some(eye), Some([yaw, pitch]), Some(level)) =
        (me.eye_position(host), me.rotation(host), player.level(host))
    else {
        return Value::Null;
    };
    let dir = view_vector(yaw, pitch);
    let along = |reach: f64| [0, 1, 2].map(|i| eye[i] + dir[i] * reach);
    let living = host.living(me);
    let reach = |id: &str| living.and_then(|l| l.attribute_value(host, id));
    let block = reach("minecraft:block_interaction_range").and_then(|reach| {
        let outcome = level
            .clip(
                host,
                eye,
                along(reach),
                ClipBlock::Outline,
                ClipFluid::None,
                CollisionContext::Entity(me),
            )
            .ok()?;
        let ClipOutcome::Hit(hit) = outcome else {
            return None;
        };
        if hit.miss {
            return None;
        }
        let mut v = block_json(host, level, hit.block);
        v["face"] = json!(block_face_name(hit.face));
        v["point"] = json!(hit.location);
        v["distance"] = json!(distance(eye, hit.location));
        Some(v)
    });
    let entity = reach("minecraft:entity_interaction_range").and_then(|reach| {
        let hit = level
            .ray_trace_nearest_entity(host, eye, along(reach), 0.0, Some(me), &mut |e| {
                is_mob(host, e)
            })
            .ok()??;
        let entity = hit.entity;
        Some(json!({
            "id": entity.id(),
            "type": type_id(host, entity),
            "health": host.living(entity).and_then(|l| l.health(host)),
            "distance": distance(eye, hit.location),
            "pos": entity.position(host),
        }))
    });
    let kind = match (&block, &entity) {
        (Some(b), Some(e)) if e["distance"].as_f64() <= b["distance"].as_f64() => "entity",
        (None, Some(_)) => "entity",
        (Some(_), _) => "block",
        (None, None) => "none",
    };
    json!({ "kind": kind, "block": block, "entity": entity })
}

/// `entities [RADIUS] [TYPE]`: the mobs, dropped items and experience orbs within `radius` of
/// the player (of `kind` only, when named), nearest first, and how many of each the client
/// tracks in all.
pub fn entities_value(host: &dyn ClientHost, radius: f64, kind: Option<&str>) -> Value {
    let Some(player) = host.local_player() else {
        return json!({ "entities": [] });
    };
    let me_entity = player.entity();
    let (Some(me), Some(level)) = (me_entity.position(host), player.level(host)) else {
        return json!({ "entities": [] });
    };
    let want = kind.map(namespaced);
    let mut list: Vec<(f64, Value)> = Vec::new();
    let (mut mobs, mut items, mut orbs) = (0usize, 0usize, 0usize);
    visit_loaded(host, level, me, |entity| {
        if entity == me_entity {
            return;
        }
        let v = if is_mob(host, entity) {
            mobs += 1;
            let living = host.living(entity);
            let mut v = json!({
                "id": entity.id(),
                "kind": "mob",
                "health": living.and_then(|l| l.health(host)),
                "baby": living.and_then(|l| l.baby(host)),
                "hurt_time": living.and_then(|l| l.hurt_time(host)),
            });
            // VillagerData as the server synced it.
            if let Some(merchant) = host.merchant(entity)
                && let Some(profession) = merchant.profession(host)
            {
                v["villager"] = json!({
                    "type": merchant.villager_type(host).map(|t| t.trim_start_matches("minecraft:").to_owned()),
                    "profession": profession,
                    "level": merchant.level(host),
                });
            }
            v
        } else if let Some(item) = host.item_entity(entity) {
            items += 1;
            let stack = item.with_stack(host, |view| view.project()).flatten();
            json!({
                "id": entity.id(),
                "kind": "item",
                "item": stack.as_ref().map(|s| stack_value(host, s)),
            })
        } else if let Ok(Some(orb)) = host.experience_orb(entity) {
            orbs += 1;
            json!({
                "kind": "orb",
                "value": orb.value(host).ok(),
                "velocity": entity.delta_movement(host),
            })
        } else {
            return;
        };
        let Some(pos) = entity.position(host) else {
            return;
        };
        let ty = type_id(host, entity);
        let d = distance(me, pos);
        if d <= radius && want.as_deref().is_none_or(|w| w == ty) {
            let mut v = v;
            v["type"] = json!(ty);
            v["pos"] = json!(pos);
            v["distance"] = json!(d);
            list.push((d, v));
        }
    });
    list.sort_by(|a, b| a.0.total_cmp(&b.0));
    // What the search covered, so an empty list reads as "none within the radius" rather than
    // "none at all": everything this client tracks in the columns it loads.
    json!({
        "entities": list.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "radius": radius,
        "type": want,
        "tracked": { "mobs": mobs, "items": items, "orbs": orbs },
    })
}

/// `effects`: the player's active status effects, the thrown potions in flight, and the
/// player's health.
pub fn effects_value(host: &dyn ClientHost) -> Value {
    let player = host.local_player();
    let living = player.and_then(|p| host.living(p.entity()));
    let mut active = Vec::new();
    if let Some(living) = living {
        let _ = living.visit_effects(host, &mut |effect| {
            active.push(json!({
                "id": effect.id.id(host),
                "duration": effect.duration,
                "amplifier": effect.amplifier,
            }));
            ControlFlow::Continue(())
        });
    }
    let mut thrown = Vec::new();
    if let Some((level, center)) =
        player.and_then(|p| Some((p.level(host)?, p.entity().position(host)?)))
    {
        visit_loaded(host, level, center, |entity| {
            let ty = type_id(host, entity);
            if (ty == "minecraft:splash_potion" || ty == "minecraft:lingering_potion")
                && let Some(pos) = entity.position(host)
            {
                thrown.push(pos);
            }
        });
    }
    json!({
        "effects": { "active": active, "thrown": thrown },
        "health": living.and_then(|l| l.health(host)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_are_named_by_their_normals() {
        assert_eq!(face_name([0, 1, 0]), "up");
        assert_eq!(face_name([-1, 0, 0]), "west");
        assert_eq!(face_name([0, 0, 0]), "?");
    }

    #[test]
    fn views_look_along_vanillas_vector() {
        let close = |a: [f64; 3], b: [f64; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 1e-9);
        // Yaw 0 faces south (+z), 90 west (-x); pitch 90 looks straight down.
        assert!(close(view_vector(0.0, 0.0), [0.0, 0.0, 1.0]));
        assert!(close(view_vector(90.0, 0.0), [-1.0, 0.0, 0.0]));
        assert!(close(view_vector(0.0, 90.0), [0.0, -1.0, 0.0]));
    }

    #[test]
    fn bare_ids_are_minecrafts() {
        assert_eq!(namespaced("zombie"), "minecraft:zombie");
        assert_eq!(namespaced("mymod:imp"), "mymod:imp");
    }
}
