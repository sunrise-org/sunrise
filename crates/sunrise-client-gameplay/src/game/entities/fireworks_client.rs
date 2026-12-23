use super::item_draw::owner_at;
use sunrise_assets::item_model::DisplayContext;
use sunrise_client::{block_entity_render::vertex_light, mesher::Vertex};
use sunrise_core::random::RandomSource;
use sunrise_gameplay_common::game::api_values::TryIntoApi;
use sunrise_level::particle_options::{ParticleOptions, ParticleType};
use sunrise_sim::store::key::EntityKey;

impl crate::game::ClientGame<'_> {
    /// `FireworkEntityRenderer.submit`: ground item facing camera, lit at the rocket's probe.
    pub fn rocket_geometry(
        &self,
        lp: &mut crate::game::ClientTurn,
        camera: glam::DVec3,
        alpha: f64,
        out: &mut Vec<Vertex>,
        run: &[EntityKey],
    ) {
        let orientation = glam::Mat4::from_quat(self.camera_orientation(lp));
        for &key in run {
            let Some(r) = lp.common.lv.bodies.rockets.get(key) else {
                continue;
            };
            let (Some(base), Some(pose)) = (
                self.client.replica_store.base(key),
                self.client.replicas.live_pose(key),
            ) else {
                continue;
            };
            let (id, pos, previous) = (base.id.get(), base.position(), pose.old_pos);
            // shouldRender: not while attached to an entity (`isAttachedToEntity`).
            if r.attached || r.attached_to.is_some() || self.hides_as_camera(lp, id) {
                continue;
            }
            // FireworkRocketEntity.shouldRenderAtSqrDistance: 0.25 box within 64 blocks.
            if !self.standing_entity_in_view(
                camera,
                super::entity_culling::at(previous),
                super::entity_culling::at(pos),
                alpha,
                0.25,
                0.25,
                64.0,
                0.0,
            ) {
                continue;
            }
            let p = glam::DVec3::new(
                previous.x + (pos.x - previous.x) * alpha,
                previous.y + (pos.y - previous.y) * alpha,
                previous.z + (pos.z - previous.z) * alpha,
            );
            let resolved = super::native_entity_renderers::firework_rocket_renderer();
            if resolved.is_some()
                || super::native_render_state_modifiers::has_render_state_modifiers(
                    "minecraft:firework_rocket",
                )
            {
                let partial = alpha as f32;
                let mut entity_state: mod_api::EntityRenderState =
                    mod_api::__private::built::EntityRenderState {
                        id,
                        partial,
                        age: r.life as f32 + partial,
                        yaw: 0.0,
                        pitch: 0.0,
                        position: p.to_array(),
                        size: [0.25, 0.25],
                        eye_height: 0.25 * 0.85,
                        distance_to_camera_sq: (p - camera).length_squared(),
                        living: None,
                        tnt_fuse: None,
                        orb_value: None,
                        painting: None,
                        item_frame: None,
                        rocket: Some(mod_api::__private::built::RocketRenderState {
                            stack: (r.item.count > 0)
                                .then(|| r.item.as_ref().try_into_api().ok())
                                .flatten(),
                            angled: r.angled,
                        }),
                        attachments: None,
                        equipment: None,
                    }
                    .into();
                self.apply_render_state_modifiers(
                    lp,
                    "minecraft:firework_rocket",
                    None,
                    (id != 0).then_some(id),
                    &mut entity_state,
                );
                if let Some(resolved) = resolved {
                    let entity_start = out.len();
                    self.mark_motion(
                        entity_start,
                        sunrise_gameplay_common::game::MOTION_OBJECT | u64::from(id),
                    );
                    let light = lp.common.lv.world.light(
                        p.x.floor() as i32,
                        (p.y + 0.2125).floor() as i32,
                        p.z.floor() as i32,
                    );
                    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
                    let block = [p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32];
                    if self.mod_entity_renderer_geometry_prepared(
                        lp,
                        &resolved,
                        &entity_state,
                        "minecraft:firework_rocket",
                        p - camera,
                        Some(p),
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
            self.run_stock_render_state_modifiers(lp, "minecraft:firework_rocket", id, || {
                let partial = alpha as f32;
                super::native_render_state_modifiers::basic_entity_render_state(
                    id,
                    partial,
                    r.life as f32 + partial,
                    0.0,
                    0.0,
                    p.to_array(),
                    [0.25, 0.25],
                    0.25 * 0.85,
                    camera,
                )
            });
            // `updateForNonLiving`: GROUND, owned by the rocket.
            let mut owner = owner_at(p.to_array(), 0.0, "minecraft:firework_rocket");
            owner.entity_id = Some(id);
            let state = self.resolve_item(lp, &r.item, DisplayContext::Ground, Some(&owner), 0);
            if state.is_empty() {
                continue;
            }
            let mut pose = glam::Mat4::from_translation((p - camera).as_vec3()) * orientation;
            if r.angled {
                pose *= glam::Mat4::from_rotation_z(std::f32::consts::PI)
                    * glam::Mat4::from_rotation_y(std::f32::consts::PI)
                    * glam::Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
            }
            // getLightProbePosition: the eye, 0.85 of its 0.25 height.
            let light = lp.common.lv.world.light(
                p.x.floor() as i32,
                (p.y + 0.2125).floor() as i32,
                p.z.floor() as i32,
            );
            // Frame generation and temporal upscaling follow its own flight.
            self.mark_motion(
                out.len(),
                sunrise_gameplay_common::game::MOTION_OBJECT | u64::from(id),
            );
            self.submit_item_world(lp, &state, pose, vertex_light(light), out);
        }
        self.mark_motion(out.len(), 0);
    }
    /// FireworkRocketEntity.handleEntityEvent: use the synchronized item data.
    pub(in crate::game::client_side) fn remote_firework_explosion(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
    ) {
        let camera = self.common.eye_position(&lp.common);
        let Some(key) = self.client.replicas.key_by_wire_i32(id) else {
            return;
        };
        let (Some(r), Some(base)) = (
            lp.common.lv.bodies.rockets.get(key),
            self.client.replica_store.base(key),
        ) else {
            return;
        };
        let pos = base.position();
        let at = [pos.x, pos.y, pos.z];
        let vel = base.velocity;
        let v = [vel.x, vel.y, vel.z];
        self.client.particles.0.fireworks(
            at,
            v,
            r.explosions.as_ref().clone(),
            camera.unwrap_or(at),
            !r.silent,
        );
    }
    /// The trail (`FireworkRocketEntity.tick` on a client): a spark each tick
    /// at the rocket, drifting against its motion.
    pub(in crate::game::client_side) fn rocket_spark(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        key: EntityKey,
    ) {
        let Some(base) = self.client.replica_store.base(key) else {
            return;
        };
        let pos = base.position();
        let (at, velocity_y) = ([pos.x, pos.y, pos.z], base.velocity.y);
        let g = |g: &mut sunrise_core::random::LevelRandom| g.next_gaussian() * 0.05;
        let v = [
            g(lp.common.lv.world.random.get_mut()),
            -velocity_y * 0.5,
            g(lp.common.lv.world.random.get_mut()),
        ];
        self.client
            .particles
            .0
            .add(&ParticleOptions::simple(ParticleType::Firework), at, v);
    }
}
