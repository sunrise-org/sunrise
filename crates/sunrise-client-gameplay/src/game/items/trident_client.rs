use crate::game::ClientGame;
use crate::game::client_side::replica_effects::{VisualState, display_fire_animation};
use crate::game::client_side::replicas::{LivePose, OwnedPose};
#[allow(unused_imports)]
use sunrise_client::mesher::Vertex;
use sunrise_core::{
    geometry::{Vec3, trig::DEG_TO_RAD},
    position::BlockPos,
};
use sunrise_gameplay_common::game::api_values::TryIntoApi;
use sunrise_sim::mobs::OldLiving;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::thrown_trident::{HALF, ThrownTrident};
#[allow(unused_imports)]
use sunrise_sim::{entities::arrows::Pickup, mobs::anim::Poses};
use sunrise_sim::{
    entities::arrows::{ArrowEvent, ArrowParticle, ArrowScene},
    projectiles::ProjectileWorld,
};

struct TridentDraw<'a> {
    wire: u32,
    yaw: f32,
    pitch: f32,
    flame: Option<Vec3>,
    partial: f32,
    trident: &'a ThrownTrident,
    at: [f64; 3],
    tick_count: i32,
    burning: bool,
    captured: Option<&'a super::pickups::TridentPickupRender>,
}

impl ClientGame<'_> {
    /// ThrownTridentRenderer.
    pub(in crate::game) fn trident_geometry(
        &self,
        lp: &crate::game::ClientTurn,
        camera: glam::DVec3,
        alpha: f64,
        out: &mut Vec<Vertex>,
        run: &[EntityKey],
    ) {
        // AbstractArrow.shouldRenderAtSqrDistance: ten times the default.
        let range = 10.0
            * super::entity_culling::default_range(
                glam::DVec3::splat(2.0 * HALF),
                self.view_scale(),
            );
        let view = self.client.replica_store.view();
        let live = run.iter().filter_map(|&key| {
            let t = lp.common.lv.bodies.tridents.get(key)?;
            let base = view.base(key)?;
            let wire = self.client.replicas.wire_of_key(key)?.get();
            let old = self.client.replicas.old_living(key)?;
            let previous = old.pos;
            let position = base.position();
            if self.hides_as_camera(lp, wire)
                || !self.standing_entity_in_view(
                    camera,
                    super::entity_culling::at(previous),
                    super::entity_culling::at(position),
                    alpha,
                    2.0 * HALF,
                    2.0 * HALF,
                    range,
                    1.5,
                )
            {
                return None;
            }
            let at = [
                previous.x + (position.x - previous.x) * alpha,
                previous.y + (position.y - previous.y) * alpha,
                previous.z + (position.z - previous.z) * alpha,
            ];
            let partial = alpha as f32;
            let yaw = sunrise_core::mth::rot_lerp_f32(partial, old.yaw, base.yaw);
            let pitch = sunrise_core::mth::rot_lerp_f32(partial, old.pitch, base.pitch);
            let state = VisualState {
                fire_ticks: t.fire_ticks,
                render_offset: self.renderer_offset(key, alpha),
                ..VisualState::object(base, old, self.tracked_entity_on_fire(wire))
            };
            let flame = display_fire_animation(base.kind, &state).then(|| state.flame_at(alpha));
            Some(TridentDraw {
                wire,
                yaw,
                pitch,
                flame,
                partial,
                trident: t,
                at,
                tick_count: self
                    .client
                    .replicas
                    .live_pose(key)
                    .map_or(base.tick_count as i32, |pose| pose.tick_count),
                burning: state.fire_ticks > 0 || state.shared_on_fire,
                captured: None,
            })
        });
        self.draw_tridents(lp, camera, live, out);
    }
    fn draw_tridents<'a>(
        &self,
        lp: &crate::game::ClientTurn,
        camera: glam::DVec3,
        tridents: impl Iterator<Item = TridentDraw<'a>>,
        out: &mut Vec<Vertex>,
    ) {
        let model = &self.client.trident_model;
        let uv = self
            .client
            .gui
            .atlas
            .sprites
            .get("entity/trident/trident")
            .map(|r| [r.u0, r.v0, r.u1, r.v1]);
        // The texture's OptiFine emissive overlay, drawn again full bright.
        let glow = self
            .client_res()
            .client_mob_data()
            .emissive
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .overlay("entity/trident/trident")
            .and_then(|e| self.client.gui.atlas.sprites.get(e))
            .map(|r| [r.u0, r.v0, r.u1, r.v1]);
        for draw in tridents {
            // `EntityRenderer.getPackedLightCoords`: sampled at the interpolated eye
            // position, block light 15 while burning. A pickup keeps the light and fire
            // flag extracted when it was taken.
            let l = match draw.captured {
                Some(captured) => captured.scene_light,
                None => lp.common.lv.world.light(
                    draw.at[0].floor() as i32,
                    (draw.at[1] + 0.13).floor() as i32,
                    draw.at[2].floor() as i32,
                ),
            };
            let block_light = if draw.burning { 15 } else { l & 15 };
            let packed = (u32::from(l >> 4) * 16) | ((u32::from(block_light) * 16) << 8);
            if let Some(flame) = draw.flame {
                // The flames face the camera, turned round in the front view.
                let fire_yaw = if self.client.camera_type
                    == sunrise_level::camera_math::CameraType::ThirdPersonFront
                {
                    lp.common.pl.yaw + 180.0
                } else {
                    lp.common.pl.yaw
                };
                sunrise_client::fire_render::flames(
                    [flame.x, flame.y, flame.z],
                    (2.0 * HALF) as f32,
                    (2.0 * HALF) as f32,
                    camera,
                    fire_yaw,
                    &self.client.gui.atlas.sprites,
                    l,
                    out,
                );
            }
            let resolved = super::native_entity_renderers::trident_renderer();
            if let Some(captured_state) = draw.captured.and_then(|c| c.state.as_ref()) {
                // The pickup particle submits the state captured at pick-up through the
                // registered renderer; modifiers already ran at extraction.
                if let Some(resolved) = resolved {
                    let mut entity = captured_state.clone();
                    entity.position = draw.at;
                    let dx = draw.at[0] - camera.x;
                    let dy = draw.at[1] - camera.y;
                    let dz = draw.at[2] - camera.z;
                    entity.distance_to_camera_sq = dx * dx + dy * dy + dz * dz;
                    let block = [
                        draw.at[0].floor() as i32,
                        draw.at[1].floor() as i32,
                        draw.at[2].floor() as i32,
                    ];
                    if self.mod_entity_renderer_geometry_prepared(
                        lp,
                        &resolved,
                        &entity,
                        "minecraft:trident",
                        glam::DVec3::from_array(draw.at) - camera,
                        None,
                        camera,
                        None,
                        block,
                        packed,
                        out,
                    ) {
                        continue;
                    }
                }
            } else if draw.captured.is_none()
                && (resolved.is_some()
                    || super::native_render_state_modifiers::has_render_state_modifiers(
                        "minecraft:trident",
                    ))
            {
                let mut entity = trident_render_state(
                    draw.wire,
                    draw.partial,
                    draw.at,
                    draw.yaw,
                    draw.pitch,
                    draw.tick_count,
                    draw.trident,
                    camera,
                );
                self.apply_render_state_modifiers(
                    lp,
                    "minecraft:trident",
                    None,
                    (draw.wire != 0).then_some(draw.wire),
                    &mut entity,
                );
                if let Some(resolved) = resolved {
                    let at_vec = glam::DVec3::from_array(draw.at);
                    let block = [
                        draw.at[0].floor() as i32,
                        draw.at[1].floor() as i32,
                        draw.at[2].floor() as i32,
                    ];
                    if self.mod_entity_renderer_geometry_prepared(
                        lp,
                        &resolved,
                        &entity,
                        "minecraft:trident",
                        at_vec - camera,
                        Some(at_vec),
                        camera,
                        None,
                        block,
                        packed,
                        out,
                    ) {
                        continue;
                    }
                }
            }
            let (Some(model), Some(uv)) = (model, uv) else {
                continue;
            };
            let p = glam::DVec3::from_array(draw.at) - camera;
            let base = glam::Mat4::from_translation(p.as_vec3())
                * glam::Mat4::from_rotation_y((draw.yaw - 90.0) * DEG_TO_RAD)
                * glam::Mat4::from_rotation_z((draw.pitch + 90.0) * DEG_TO_RAD);
            let poses = Poses::new(model);
            sunrise_client::mobs::render::draw(
                model,
                base,
                &poses,
                uv,
                0xFFFF_FFFF,
                packed,
                0,
                out,
            );
            if let Some(glow) = glow {
                let full = sunrise_client::mobs::render::FULL_BRIGHT;
                sunrise_client::mobs::render::draw(
                    model,
                    base,
                    &poses,
                    glow,
                    0xFFFF_FFFF,
                    full,
                    0,
                    out,
                );
            }
        }
        self.mark_motion(out.len(), 0);
    }
    pub(in crate::game::client_side) fn pickup_trident_geometry(
        &self,
        lp: &crate::game::ClientTurn,
        camera: glam::DVec3,
        alpha: f64,
        out: &mut Vec<Vertex>,
    ) {
        // ItemPickupParticle: a picked-up trident flying to its collector, drawn at partial tick 1.
        let partial = alpha as f32;
        let taken = self
            .client
            .pickups
            .0
            .live
            .iter()
            .filter_map(|p| match &p.taken {
                super::pickups::Taken::Trident(t) => Some(TridentDraw {
                    wire: p.wire,
                    yaw: sunrise_core::mth::rot_lerp_f32(partial, p.pose.old_yaw, p.pose.yaw),
                    pitch: sunrise_core::mth::rot_lerp_f32(partial, p.pose.old_pitch, p.pose.pitch),
                    flame: display_fire_animation(
                        mod_api::__private::entity_types::TRIDENT,
                        &VisualState {
                            fire_ticks: t.fire_ticks,
                            shared_on_fire: self.tracked_entity_on_fire(p.wire),
                            ..VisualState::detached(
                                p.pose.pos,
                                OldLiving {
                                    pos: p.pose.old_pos,
                                    yaw: p.pose.old_yaw,
                                    pitch: p.pose.old_pitch,
                                    head_yaw: 0.0,
                                    body_yaw: 0.0,
                                },
                            )
                        },
                    )
                    .then(|| {
                        let at = super::pickups::position(p, alpha);
                        Vec3::new(at[0], at[1], at[2])
                    }),
                    partial,
                    trident: t,
                    at: super::pickups::position(p, alpha),
                    tick_count: 0,
                    burning: p.trident_render.as_ref().is_some_and(|c| c.on_fire),
                    captured: p.trident_render.as_ref(),
                }),
                _ => None,
            });
        self.draw_tridents(lp, camera, taken, out);
    }
    /// Extract the render state, eye light, and fire flag at `handleTakeItemEntity`
    /// (`extractEntity(from, 1.0F)`), so the pickup particle submits through the
    /// registered renderer with modifiers already applied once.
    pub(in crate::game::client_side) fn extract_trident_pickup(
        &self,
        lp: &crate::game::ClientTurn,
        wire: u32,
        pose: &OwnedPose,
        t: &ThrownTrident,
    ) -> super::pickups::TridentPickupRender {
        let at = [pose.pos.x, pose.pos.y, pose.pos.z];
        let key = self.client.replicas.key_by_wire_i32(wire as i32);
        let tick_count = key
            .and_then(|key| self.client.replicas.live_pose(key))
            .map(|pose| pose.tick_count)
            .or_else(|| {
                key.and_then(|key| self.client.replica_store.base(key))
                    .map(|base| base.tick_count as i32)
            })
            .unwrap_or(0);
        let on_fire = display_fire_animation(
            mod_api::__private::entity_types::TRIDENT,
            &VisualState {
                fire_ticks: t.fire_ticks,
                shared_on_fire: self.tracked_entity_on_fire(wire),
                ..VisualState::detached(
                    pose.pos,
                    OldLiving {
                        pos: pose.old_pos,
                        yaw: pose.old_yaw,
                        pitch: pose.old_pitch,
                        head_yaw: 0.0,
                        body_yaw: 0.0,
                    },
                )
            },
        );
        let state = if super::native_entity_renderers::trident_renderer().is_some()
            || super::native_render_state_modifiers::has_render_state_modifiers("minecraft:trident")
        {
            let mut state = trident_render_state(
                wire,
                1.0,
                at,
                pose.yaw,
                pose.pitch,
                tick_count,
                t,
                glam::DVec3::from_array(at),
            );
            self.apply_render_state_modifiers(
                lp,
                "minecraft:trident",
                None,
                (wire != 0).then_some(wire),
                &mut state,
            );
            Some(state)
        } else {
            None
        };
        super::pickups::TridentPickupRender {
            state,
            scene_light: lp.common.lv.world.light(
                at[0].floor() as i32,
                (at[1] + 0.13).floor() as i32,
                at[2].floor() as i32,
            ),
            on_fire,
        }
    }
    pub(in crate::game) fn client_in_rain(
        &self,
        lp: &crate::game::ClientTurn,
        at: Vec3,
        top: f64,
    ) -> bool {
        let p = BlockPos::new(
            at.x.floor() as i32,
            at.y.floor() as i32,
            at.z.floor() as i32,
        );
        let up = BlockPos::new(p.x, top.floor() as i32, p.z);
        self.raining_at(lp, p) || self.raining_at(lp, up)
    }
    /// Client-side `TridentItem.releaseUsing` for Riptide spin prediction.
    pub(in crate::game) fn client_release_trident(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        ticks: u32,
    ) {
        if ticks < 10 {
            return;
        }
        let Some(stack) = self.common.held(&lp.common).cloned() else {
            return;
        };
        if self.common.eye_position(&lp.common).is_none() {
            return;
        }
        let riptide = stack.enchantment_level("minecraft:riptide");
        if riptide == 0 || !self.in_water_or_rain(lp) || self.remote_riding() {
            return;
        }
        if stack.damage >= self.trident_max_damage(&stack).saturating_sub(1) {
            return;
        }
        let spin_stack = self.common.held(&lp.common).cloned();
        let strength = 1.5 + 0.75 * (riptide as f32 - 1.0);
        use sunrise_core::geometry::trig;
        let (y, x) = (
            f64::from(lp.common.pl.yaw * trig::DEG_TO_RAD),
            f64::from(lp.common.pl.pitch * trig::DEG_TO_RAD),
        );
        let xd = -trig::sin(y) * trig::cos(x);
        let yd = -trig::sin(x);
        let zd = trig::cos(y) * trig::cos(x);
        let scale = strength / f64::from(xd * xd + yd * yd + zd * zd).sqrt() as f32;
        if let Some(p) = lp.common.pl.player.as_mut() {
            p.velocity = Vec3::new(
                p.velocity.x + f64::from(xd * scale),
                p.velocity.y + f64::from(yd * scale),
                p.velocity.z + f64::from(zd * scale),
            );
            p.auto_spin_attack_ticks = 20;
            p.auto_spin_attack_dmg = 8.0;
            p.auto_spin_attack_item = spin_stack;
        }
        if lp
            .common
            .pl
            .player
            .as_ref()
            .is_some_and(|p| p.ground.on_ground)
        {
            let _ = self.move_local_player(
                lp,
                sunrise_world::entity_move::MoverType::SelfMovement,
                Vec3::new(0.0, f64::from(1.1999999f32), 0.0),
                true,
            );
        }
    }
}

/// `ThrownTrident.WATER_INERTIA`, the float its water drag scales the motion by.
const WATER_INERTIA: f32 = 0.99;

/// Extracts a thrown trident's frame with its family payload using the shared builder.
/// `age` is the client `Entity.tickCount` plus the partial tick.
#[allow(clippy::too_many_arguments)]
fn trident_render_state(
    wire: u32,
    partial: f32,
    at: [f64; 3],
    yaw: f32,
    pitch: f32,
    tick_count: i32,
    t: &ThrownTrident,
    camera: glam::DVec3,
) -> mod_api::EntityRenderState {
    mod_api::EntityRenderStateBuilder::new(wire, partial, at, camera.to_array())
        .age(tick_count as f32 + partial)
        .rotation(yaw, pitch)
        .size([2.0 * HALF as f32, 2.0 * HALF as f32], 0.13)
        .payload(mod_api::EntityRenderPayload::Trident(
            mod_api::__private::built::TridentRenderState {
                stack: (t.stack.count > 0)
                    .then(|| t.stack.try_into_api().ok())
                    .flatten(),
                foil: t.foil,
                in_ground: t.in_ground,
                shake: t.shake,
            }
            .into(),
        ))
        .build()
}

/// What `ThrownTrident.tick` reads off the owner a Loyalty trident returns to.
pub(in crate::game) struct ReturnOwner {
    pub eye: Vec3,
    pub alive: bool,
    pub is_player: bool,
    pub width: f32,
}

/// `ThrownTrident.tick` on a server's client: flies on between updates, emits crit streaks and returns by Loyalty; true when discarded.
pub(in crate::game) fn remote_tick(
    t: &mut ThrownTrident,
    pose: &mut LivePose,
    (position, velocity): (&mut Vec3, &mut Vec3),
    scene: &ArrowScene<'_, '_>,
    w: &impl ProjectileWorld,
    owner: Option<ReturnOwner>,
    events: &mut Vec<(Vec3, ArrowEvent)>,
) -> bool {
    pose.old_pos = *position;
    pose.old_yaw = t.yaw;
    pose.old_pitch = t.pitch;
    t.tick_timers();
    // `isAcceptibleReturnOwner` (a client's owner is never a `ServerPlayer`), then a non-player owner's reach.
    if t.loyalty > 0
        && (t.dealt_damage || t.no_physics)
        && let Some(owner) = &owner
        && (!owner.alive
            || (!owner.is_player && position.distance(owner.eye) < f64::from(owner.width) + 1.0))
    {
        return true;
    }
    t.loyalty_return(position, velocity, owner.map(|o| o.eye));
    if t.was_touching_water || scene.in_rain(*position) {
        t.fire_ticks = t.fire_ticks.min(0);
    }
    // AbstractArrow.tick releases a changed block only on the server; clients release from the non-SELF move after a piston push.
    if t.in_ground && !t.no_physics {
        t.in_ground_time += 1;
        t.fire_ticks = scene
            .apply_block_effects(*position, *position, t.fire_ticks, |_, _, _| {})
            .0;
        return false;
    }
    let original = *position;
    let movement = *velocity;
    if t.critical {
        for i in 0..4 {
            let f = f64::from(i) / 4.0;
            events.push((
                original,
                ArrowEvent::Particle {
                    kind: ArrowParticle::Crit,
                    position: Vec3::new(
                        original.x + movement.x * f,
                        original.y + movement.y * f,
                        original.z + movement.z * f,
                    ),
                    velocity: Vec3::new(-movement.x, -movement.y + 0.2, -movement.z),
                },
            ));
        }
    }
    if t.was_touching_water {
        let drag = movement.scale(f64::from(WATER_INERTIA));
        for _ in 0..4 {
            events.push((
                original,
                ArrowEvent::Particle {
                    kind: ArrowParticle::Bubble,
                    position: Vec3::new(
                        original.x - drag.x * 0.25,
                        original.y - drag.y * 0.25,
                        original.z - drag.z * 0.25,
                    ),
                    velocity: drag,
                },
            ));
        }
    }
    if t.no_physics {
        t.fly_without_physics(position, velocity);
    } else {
        t.in_ground_time = 0;
        t.turn_towards_movement(movement);
        let to = original.add_vector(movement);
        match w.clip(original, to) {
            Some((at, _, _)) => {
                t.stick_in_block(position, velocity, at, movement);
                // AbstractArrow.onHitBlock: setCritArrow(false).
                t.critical = false;
            }
            None => *position = to,
        }
        t.finish_flight_motion(velocity);
    }
    // Entity.baseTick on a client: the water it ends in, the fluid's push, and no fire of its own.
    t.was_touching_water = scene.in_water(*position);
    *velocity = w.pushed_by_currents(t.bounds_at(*position), *velocity);
    t.fire_ticks = t.fire_ticks.min(0);
    false
}

use sunrise_gameplay_common::game::weather::WeatherGameExt as _;

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::piston_push::PistonPushGameExt1 as _;
