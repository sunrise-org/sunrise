#[cfg(feature = "client")]
use super::Dim;
use sunrise_client::{gfx::CelestialBody, mesher::Vertex};
#[cfg(feature = "client")]
use sunrise_core::geometry::{Aabb, Vec3};
#[cfg(feature = "client")]
use sunrise_core::{jmath, random::RandomSource};
#[cfg(feature = "client")]
use sunrise_items::items::ItemStack;
#[cfg(feature = "client")]
use sunrise_level::environment::Environment;
#[cfg(feature = "client")]
use sunrise_level::particle_options::{ParticleOptions, ParticleType};
#[cfg(feature = "client")]
use sunrise_sim::store::key::EntityKey;

#[cfg(feature = "client")]
pub(in crate::game) struct CrystalDrawFrame<'a> {
    pub(in crate::game) model: &'a sunrise_client::mobs::Part,
    pub(in crate::game) uv: [f32; 4],
    pub(in crate::game) partial: f32,
}

/// item/generated's ground display `translation [0, 2, 0]` is 2/16 of a block, and
/// ThrownItemRenderer draws the eye at scale 1.0.
pub(in crate::game) const GROUND_LIFT: f32 = 0.125;

/// `ThrownItemRenderer.submit`: the four camera-facing vertices of an eye of ender at `at` (the
/// entity's position; the quad itself is lifted above it). `right` and `up` are the camera's axes
/// times the quad's 0.25 half extent.
pub(in crate::game) fn eye_quad(
    at: glam::Vec3,
    right: glam::Vec3,
    up: glam::Vec3,
    r: sunrise_client::hud::Rect,
) -> [Vertex; 4] {
    // The lift is along the billboard's own up axis (the camera's up, so world +Y only at pitch 0):
    // item/ender_eye parents item/generated with no display override, so its ground transform's
    // `translation [0, 2, 0]` = 0.125 blocks applies here.
    let c = at + up.normalize() * GROUND_LIFT;
    [
        (c - right - up, [r.u0, r.v1]),
        (c + right - up, [r.u1, r.v1]),
        (c + right + up, [r.u1, r.v0]),
        (c - right + up, [r.u0, r.v0]),
    ]
    .map(|(pos, uv)| Vertex {
        normal: [0; 4],
        pos: pos.to_array(),
        uv,
        layer: 0,
        color: 0xFFFF_FFFF,
        light: (15 * 16) | ((15 * 16) << 8),
        glint_uv: [0.0, 0.0],
    })
}

/// SkyRenderer.renderEndFlash's quad: the end_flash `sprite` at height 100, scale 60, turned by
/// `pose`, at `intensity`; none when the flash is out or has no sprite. Each quad comes with what
/// it is (`Frame::celestial_bodies`).
pub(in crate::game) fn end_flash_quad(
    sprite: Option<sunrise_client::hud::Rect>,
    intensity: f32,
    pose: glam::Mat4,
) -> (Vec<Vertex>, Vec<CelestialBody>) {
    let mut out = Vec::new();
    if intensity > 1e-5
        && let Some(r) = sprite
    {
        let level = (intensity.clamp(0.0, 1.0) * 255.0) as u32;
        let color = level << 24 | level << 16 | level << 8 | level;
        let corners = [
            (-1.0, -1.0, [r.u0, r.v0]),
            (1.0, -1.0, [r.u1, r.v0]),
            (1.0, 1.0, [r.u1, r.v1]),
            (-1.0, 1.0, [r.u0, r.v1]),
        ];
        for (x, z, uv) in corners {
            let p = pose.transform_point3(glam::Vec3::new(x * 60.0, 100.0, z * 60.0));
            out.push(Vertex {
                normal: [0; 4],
                pos: p.to_array(),
                uv,
                layer: 2,
                color,
                light: 0,

                glint_uv: [0.0, 0.0],
            });
        }
    }
    let bodies = vec![CelestialBody::EndFlash; out.len() / 4];
    (out, bodies)
}

#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    /// The environment attributes the frame draws: the packs' Polytone layers over the
    /// current dimension's, when a pack has some. Gameplay keeps `dim_environment`. A client of a
    /// server draws the type its server sent, with the packs' layers over it where they have a
    /// stack of that type.
    pub fn view_environment(&self, lp: &crate::game::ClientTurn) -> &Environment {
        if let Some(own) = self.client.remote.as_ref().and_then(|r| {
            r.level_pack_environment
                .as_deref()
                .or(r.level_environment.as_deref())
        }) {
            return own;
        }
        match (&self.client.client_pack.environments, lp.common.lv.dim()) {
            (Some(e), Dim::Overworld) => &e[0],
            (Some(e), Dim::Nether) => &e[1],
            (Some(e), Dim::End) => &e[2],
            (None, _) | (_, Dim::Extra(_)) => self.dim_environment(lp),
        }
    }

    /// SkyRenderer.renderEndFlash, drawn after the renderer's resident sky mesh: its quad, if
    /// any, with what it is.
    pub(in crate::game) fn end_flash_geometry(&self) -> (Vec<Vertex>, Vec<CelestialBody>) {
        // The old combined sky/flash draw also skipped the flash without a sky sprite.
        if !self
            .client
            .gui
            .atlas
            .sprites
            .contains_key("environment/end_sky")
        {
            return (Vec::new(), Vec::new());
        }
        let intensity = self
            .common
            .end
            .flash
            .intensity(self.common.clock.fraction() as f32);
        let sprite = self
            .client
            .gui
            .atlas
            .sprites
            .get("environment/celestial/end_flash");
        end_flash_quad(sprite.copied(), intensity, self.common.end.flash.pose())
    }

    /// Iris's `endFlashIntensity` and the flash's direction (camera-relative, length 100: the
    /// sprite's centre), for shader packs; no flash outside the End.
    pub(in crate::game) fn end_flash_for_pack(
        &self,
        lp: &crate::game::ClientTurn,
        partial: f32,
    ) -> (f32, glam::Vec3) {
        if self.dimension_type(lp).skybox != sunrise_world::dimension_type::Skybox::End {
            return (0.0, glam::Vec3::ZERO);
        }
        let flash = &self.common.end.flash;
        (
            flash.intensity(partial).clamp(0.0, 1.0),
            flash
                .pose()
                .transform_point3(glam::Vec3::new(0.0, 100.0, 0.0)),
        )
    }

    /// `EndCrystalRenderer.submit`: the crystal and its beam to the respawn target.
    pub(in crate::game) fn end_crystal_geometry(
        &self,
        lp: &crate::game::ClientTurn,
        key: EntityKey,
        crystal: &sunrise_gameplay_common::game::dragon_common::Crystal,
        frame: &CrystalDrawFrame<'_>,
        camera: glam::DVec3,
        out: &mut Vec<Vertex>,
    ) {
        let store = self.client.replica_store.view();
        let (Some(base), Some(wire)) = (store.base(key), self.client.replicas.wire_of_key(key))
        else {
            return;
        };
        let id = wire.get();
        if self.hides_as_camera(lp, id) {
            return;
        }
        let p = base.position();
        let feet = glam::DVec3::new(p.x, p.y, p.z);
        let rel = feet - camera;
        if rel.length_squared() > 256.0 * 256.0 {
            return;
        }
        let age = crystal.time as f32 + frame.partial;
        self.run_stock_render_state_modifiers(lp, "minecraft:end_crystal", id, || {
            super::native_render_state_modifiers::basic_entity_render_state(
                id,
                frame.partial,
                age,
                0.0,
                0.0,
                feet.to_array(),
                [2.0, 2.0],
                2.0 * 0.85,
                camera,
            )
        });
        let light = lp.common.lv.world.light(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
        let poses = sunrise_client::end_crystal::poses(frame.model, age, crystal.show_bottom);
        // poseStack.scale(2) then translate(0, -0.5, 0), not flipped.
        let base = glam::Mat4::from_translation(rel.as_vec3())
            * glam::Mat4::from_scale(glam::Vec3::splat(2.0))
            * glam::Mat4::from_translation(glam::Vec3::new(0.0, -0.5, 0.0));
        let start = out.len();
        self.mark_entity(start, "minecraft:end_crystal");
        self.mark_motion(start, 0);
        sunrise_client::mobs::render::draw(
            frame.model,
            base,
            &poses,
            frame.uv,
            0xFFFF_FFFF,
            packed,
            0,
            out,
        );
        // HDR output: the crystal shines; its tier's window leaves the dark base alone.
        for v in &mut out[start..] {
            v.layer |= u32::from(sunrise_client::mesher::BRIGHT) << 16;
        }
        #[cfg(test)]
        super::native_render_pair_tests::witness_body(id, start, out.len());
        if let Some(target) = crystal.beam {
            // The beam from the target's centre up to the bobbing crystal.
            let from = glam::DVec3::new(
                f64::from(target[0]) + 0.5,
                f64::from(target[1]) + 0.5,
                f64::from(target[2]) + 0.5,
            );
            let delta = feet - from
                + glam::DVec3::new(0.0, f64::from(sunrise_client::end_crystal::y(age)), 0.0);
            self.crystal_beam(from, delta, age, camera, out);
        }
    }

    /// ThrownItemRenderer: the ender eye item facing the camera.
    pub(in crate::game) fn eye_geometry(
        &self,
        lp: &crate::game::ClientTurn,
        camera: glam::DVec3,
        out: &mut Vec<Vertex>,
    ) {
        let Some(r) = self.client.gui.atlas.sprites.get("item/ender_eye").copied() else {
            return;
        };
        let alpha = self.common.clock.fraction();
        let (yaw, pitch) = (
            jmath::to_radians(f64::from(lp.common.pl.yaw)),
            jmath::to_radians(f64::from(lp.common.pl.pitch)),
        );
        let right = glam::Vec3::new(-jmath::cos(yaw) as f32, 0.0, -jmath::sin(yaw) as f32) * 0.25;
        let up = glam::Vec3::new(
            (-jmath::sin(yaw) * jmath::sin(pitch)) as f32,
            jmath::cos(pitch) as f32,
            (jmath::cos(yaw) * jmath::sin(pitch)) as f32,
        ) * 0.25;
        for eye in &self.common.end.eyes {
            if self.hides_as_camera(lp, eye.id) {
                continue;
            }
            let p = eye.previous + (eye.position - eye.previous) * alpha - camera;
            out.extend(eye_quad(p.as_vec3(), right, up, r));
        }
    }

    pub(in crate::game::client_side) fn begin_crystal_geometry(
        &self,
        lp: &crate::game::ClientTurn,
    ) -> Option<CrystalDrawFrame<'_>> {
        if lp.common.lv.bodies.crystals.is_empty() {
            return None;
        }
        let model = self.client.crystal_model.as_ref()?;
        let r = self
            .client
            .gui
            .atlas
            .sprites
            .get("entity/end_crystal/end_crystal")?;
        Some(CrystalDrawFrame {
            model,
            uv: [r.u0, r.v0, r.u1, r.v1],
            partial: self.common.clock.fraction() as f32,
        })
    }
    /// LightmapRenderStateExtractor: End flashes add to the sky light factor
    /// unless Hide Lightning Flashes is on (the sky sprite is not gated), a
    /// third of it under a boss bar's world fog.
    pub(in crate::game::client_side) fn end_flash_sky(
        &self,
        lp: &crate::game::ClientTurn,
        sky: &mut sunrise_level::environment::Sky,
        partial: f64,
    ) {
        if self.dimension_type(lp).skybox == sunrise_world::dimension_type::Skybox::End
            && !self.client.settings.file.bool("hideLightningFlashes")
        {
            let intensity = self.common.end.flash.intensity(partial as f32);
            sky.sky_light_factor += if self.client.boss_overlay.should_create_world_fog() {
                intensity / 3.0
            } else {
                intensity
            };
        }
    }
    /// `LevelEventHandler` 2003: a shattered eye's item crumbs and two rings
    /// of portal particles drawn in towards it.
    pub(in crate::game) fn eye_break_particles(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        pos: [i32; 3],
    ) {
        let (x, y, z) = (
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]),
            f64::from(pos[2]) + 0.5,
        );
        let crumbs = self.item_particle(lp, &ItemStack::new("minecraft:ender_eye", 1));
        for _ in 0..8 {
            let r = self.client.particles.0.random();
            let v = [
                r.next_gaussian() * 0.15,
                r.next_double() * 0.2,
                r.next_gaussian() * 0.15,
            ];
            self.client.particles.0.add(&crumbs, [x, y, z], v);
        }
        let portal = ParticleOptions::simple(ParticleType::Portal);
        let mut angle = 0.0f64;
        while angle < std::f64::consts::PI * 2.0 {
            let (c, s) = (jmath::cos(angle), jmath::sin(angle));
            let at = [x + c * 5.0, y - 0.4, z + s * 5.0];
            self.client
                .particles
                .0
                .add(&portal, at, [c * -5.0, 0.0, s * -5.0]);
            self.client
                .particles
                .0
                .add(&portal, at, [c * -7.0, 0.0, s * -7.0]);
            angle += std::f64::consts::PI / 20.0;
        }
    }
    /// `EyeOfEnder.tick` on a server's client: the fluid currents push each eye's last known motion (`Entity.updateFluidInteraction`), then it moves by it; only the server steers it.
    pub(in crate::game::client_side) fn tick_remote_eyes(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) {
        let side = self.client_mob_side(lp);
        let actors = crate::game::client_side::scoreboard_client::ClientActors::new(
            &self.client,
            &lp.common.lv,
        );
        let world = self.client_mob_world_base(lp, &[], &side, &actors);
        // EntityType.EYE_OF_ENDER is 0.25 x 0.25.
        let pushed: Vec<Vec3> = self
            .common
            .end
            .eyes
            .iter()
            .map(|e| {
                let (at, half) = (e.position, 0.125);
                let bounds = Aabb::new(
                    Vec3::new(at.x - half, at.y, at.z - half),
                    Vec3::new(at.x + half, at.y + 0.25, at.z + half),
                );
                world
                    .pushed_by_currents(bounds, Vec3::new(e.velocity.x, e.velocity.y, e.velocity.z))
            })
            .collect();
        for (eye, v) in self.common.end.eyes.iter_mut().zip(pushed) {
            eye.velocity = glam::DVec3::new(v.x, v.y, v.z);
        }
        self.common.end.step_remote_eyes();
    }
    /// `EyeOfEnder.tick` on a client: behind each eye (a quarter of its last
    /// move back), four bubbles in water, else a portal particle.
    pub(in crate::game::client_side) fn eye_particles(&mut self, lp: &mut crate::game::ClientTurn) {
        for i in 0..self.common.end.eyes.len() {
            let e = &self.common.end.eyes[i];
            let movement = (e.position - e.previous).to_array();
            let origin = (e.position - (e.position - e.previous) * 0.25).to_array();
            let block = origin.map(|v| v.floor() as i32);
            let water = self
                .common
                .res
                .facts()
                .get(lp.common.lv.world.block(block[0], block[1], block[2]))
                .fluid
                == sunrise_items::blocks::Fluid::Water;
            if water {
                let bubble = ParticleOptions::simple(ParticleType::Bubble);
                for _ in 0..4 {
                    self.client.particles.0.add(&bubble, origin, movement);
                }
            } else {
                let r = self.client.particles.0.random();
                let x = origin[0] + r.next_double() * 0.6 - 0.3;
                let z = origin[2] + r.next_double() * 0.6 - 0.3;
                let portal = ParticleOptions::simple(ParticleType::Portal);
                self.client
                    .particles
                    .0
                    .add(&portal, [x, origin[1] - 0.5, z], movement);
            }
        }
    }
    /// `ClientLevel.tick`'s End flash, on every client in the End:
    /// `EndFlashState.tick`, and when a flash starts (not under the credits)
    /// its `DirectionalSoundInstance`, played 30 ticks later from the camera
    /// toward the flash.
    pub(in crate::game::client_side) fn tick_end_flash(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) {
        if self.dimension_type(lp).skybox != sunrise_world::dimension_type::Skybox::End {
            return;
        }
        // getDefaultClockTime: the End's own clock (the client keeps the
        // dimension's default clock in day_time), not the game time.
        let day_time = self.common.day_time(&lp.common.lv);
        self.common.end.flash.tick(day_time);
        if self.common.end.flash.started_this_tick() && self.client.win.is_none() {
            let flash = &self.common.end.flash;
            let instance = sunrise_client::sound_engine::SoundInstance::directional(
                "minecraft:weather.end_flash",
                sunrise_game_data::sound_source::WEATHER,
                sunrise_level::random_source::create(),
                self.client.audio.0.listener,
                flash.x_angle,
                flash.y_angle,
            );
            self.play_audio_instance_after(lp, instance, 30);
        }
    }
}

use sunrise_gameplay_common::game::end_common::EndGameExt as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

#[cfg(test)]
pub(in crate::game) mod tests {
    use super::*;
    use sunrise_gameplay_common::game::end_state::flash_pose;

    /// The End's flash quad says it is the End's flash, and there is no entry without the quad.
    #[test]
    fn the_end_flash_quad_is_the_end_flash() {
        let sprite = sunrise_client::hud::Rect {
            u0: 0.25,
            v0: 0.0,
            u1: 0.375,
            v1: 0.125,
            w: 16,
            h: 16,
        };
        let pose = flash_pose(-60.0, 30.0);
        let (quad, bodies) = end_flash_quad(Some(sprite), 1.0, pose);
        assert_eq!((quad.len(), bodies), (4, vec![CelestialBody::EndFlash]));
        for (sprite, intensity) in [(Some(sprite), 0.0), (None, 1.0)] {
            let (quad, bodies) = end_flash_quad(sprite, intensity, pose);
            assert!(quad.is_empty() && bodies.is_empty());
        }
    }
}
