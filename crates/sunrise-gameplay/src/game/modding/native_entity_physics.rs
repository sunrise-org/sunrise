//! An entity's `Entity.noPhysics` for native server mods, through an
//! `EntityRef` (docs/modding/src/how-to/native-mods.md, "Entity and level
//! handles"): whether its moves pass through blocks. Offered only for the
//! kinds whose flag has one value between ticks; an item recomputes its own
//! inside its tick, so it reads None, as do the other kinds, a stale handle
//! and a client. The write is refused for the three kinds whose own tick
//! rewrites the flag; the ender dragon, an area-effect cloud, an ominous item
//! spawner and a shulker bullet take it, starting from the true value their
//! constructors set.
use super::commands::{Target, body_by_id, body_by_id_mut, entity_key_of};
use super::native_mob_refs::{mob_body, mob_body_mut};
use mod_api::EntityRef;
use sunrise_sim::mobs::Species;
use sunrise_sim::projectiles::{Projectile, ProjectileKind};
use sunrise_sim::store::base::RemovalReason;
use sunrise_sim::store::key::EntityKey;

impl crate::game::ServerGame<'_> {
    /// `Entity.noPhysics`: a player's is whether it spectates (`Player.tick`
    /// sets it from `isSpectator`); a general row's is the flag a mod wrote, false until
    /// then (nothing rewrites it); a mob's is the flag a mod wrote, false
    /// until then (a vex sets it only for the length of its own tick); an
    /// arrow's or a trident's is its `AbstractArrow.noPhysics`, set once a
    /// loyal trident turns back. The ender dragon, an area-effect cloud, an
    /// ominous item spawner and a shulker bullet set it in their constructors
    /// and never clear it, so theirs is the value a mod wrote, or that
    /// constructor default (`true`) until then. An armor stand's is recomputed
    /// on load, so it keeps a written value only until then; a kind Sunrise
    /// does not simulate keeps it in its saved compound.
    pub(in crate::game) fn entity_no_physics(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<bool> {
        match self.native_entity_target(lp, entity)? {
            Target::Player => Some(lp.common.pl.player.as_ref()?.spectator),
            Target::Guest(conn) => Some(
                self.command_guest_read(lp, conn)?
                    .body
                    .body
                    .motion()?
                    .spectator,
            ),
            Target::Mob(id) => Some(mob_body(lp, id)?.no_physics),
            Target::General(id) => {
                Some(body_by_id(&lp.common.lv.store, &lp.common.lv.bodies.general, id)?.no_physics)
            }
            Target::Dragon(id) | Target::Cloud(id) | Target::Spawner(id) | Target::Bolt(id) => {
                Some(self.stored_no_physics(lp, id))
            }
            Target::Projectile(id) => {
                let p = body_by_id(&lp.common.lv.store, &lp.common.lv.bodies.projectiles, id)?;
                match (&p.kind, &p.arrow) {
                    (ProjectileKind::ShulkerBullet { .. }, _) => {
                        Some(self.stored_no_physics(lp, id))
                    }
                    (_, Some(arrow)) => Some(arrow.no_physics),
                    _ => None,
                }
            }
            Target::Trident(id) => {
                Some(body_by_id(&lp.common.lv.store, &lp.common.lv.bodies.tridents, id)?.no_physics)
            }
            Target::Stand(id) => {
                let stand = body_by_id(&lp.common.lv.store, &lp.common.lv.bodies.armor_stands, id)?;
                Some(stand.no_physics.unwrap_or(stand.marker || stand.no_gravity))
            }
            Target::Other(id) => Some(
                lp.common
                    .lv
                    .persist
                    .raw
                    .get(&id)
                    .is_some_and(|tag| sunrise_sim::entity_nbt::flag(tag, "NoPhysics")),
            ),
            _ => None,
        }
    }

    /// `Entity.noPhysics` for a kind that keeps no field of its own: the value
    /// a mod wrote, or the kind's constructor default (`true` for the dragon,
    /// an area-effect cloud, an ominous item spawner and a shulker bullet).
    fn stored_no_physics(&self, lp: &crate::game::server_side::ServerTurn, id: u32) -> bool {
        lp.common
            .lv
            .persist
            .no_physics
            .get(&id)
            .copied()
            .unwrap_or(true)
    }

    /// `Entity.noPhysics` for a native server mod: the value
    /// `entity_no_physics` reads. Server-only; a player, an item entity and a
    /// vex rewrite the flag every tick (`Player.tick`, `ItemEntity.tick`,
    /// `Vex.tick`), so they are refused by kind, and so is a client's write.
    /// An arrow's or a trident's write carries the synced flag clients read.
    /// An armor stand recomputes the flag on load, so its write is not
    /// persisted; an unsimulated kind keeps it in its saved compound. The
    /// dragon, an area-effect cloud, an ominous item spawner and a shulker
    /// bullet take the write, which replaces their constructor's `true`.
    pub(in crate::game) fn entity_set_no_physics(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        no_physics: bool,
    ) -> bool {
        if !self.common.is_logical_server() {
            return false;
        }
        match self.native_entity_target(lp, entity) {
            Some(Target::Mob(id)) => {
                let Some(mob) = mob_body_mut(lp, id) else {
                    return false;
                };
                if mob.species() == Species::Vex {
                    return false;
                }
                mob.no_physics = no_physics;
                true
            }
            Some(Target::General(id)) => {
                let lv = &mut lp.common.lv;
                body_by_id_mut(&lv.store, &mut lv.bodies.general, id).is_some_and(|row| {
                    row.no_physics = no_physics;
                    true
                })
            }
            Some(
                Target::Dragon(id) | Target::Cloud(id) | Target::Spawner(id) | Target::Bolt(id),
            ) => {
                lp.common.lv.persist.no_physics.insert(id, no_physics);
                true
            }
            Some(Target::Projectile(id)) => {
                let lv = &mut lp.common.lv;
                let Some(p) = body_by_id_mut(&lv.store, &mut lv.bodies.projectiles, id) else {
                    return false;
                };
                if matches!(p.kind, ProjectileKind::ShulkerBullet { .. }) {
                    lv.persist.no_physics.insert(id, no_physics);
                    return true;
                }
                p.set_no_physics(no_physics)
            }
            Some(Target::Trident(id)) => {
                let lv = &mut lp.common.lv;
                body_by_id_mut(&lv.store, &mut lv.bodies.tridents, id).is_some_and(|t| {
                    t.set_no_physics(no_physics);
                    true
                })
            }
            Some(Target::Stand(id)) => {
                let lv = &mut lp.common.lv;
                body_by_id_mut(&lv.store, &mut lv.bodies.armor_stands, id).is_some_and(|s| {
                    s.no_physics = Some(no_physics);
                    true
                })
            }
            Some(Target::Other(id)) => {
                if body_by_id(&lp.common.lv.store, &lp.common.lv.bodies.others, id).is_none() {
                    return false;
                }
                use sunrise_core::nbt::Tag;
                let mut compound = match lp.common.lv.persist.raw.get(&id) {
                    Some(Tag::Compound(map)) => map.clone(),
                    _ => sunrise_core::nbt::Compound::new(),
                };
                if no_physics {
                    compound.insert("NoPhysics".into(), Tag::Byte(1));
                } else {
                    compound.remove(&sunrise_core::nbt::JavaString::from("NoPhysics"));
                }
                lp.common.lv.persist.raw.insert(id, Tag::Compound(compound));
                true
            }
            _ => false,
        }
    }

    /// `/kill` and the native discard drop a projectile from its list: the
    /// `noPhysics` write stored for a shulker bullet leaves with it.
    pub(in crate::game::server_side) fn remove_projectile(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        let removed = entity_key_of(&lp.common.lv.store, id)
            .and_then(|key| self.remove_projectile_at(lp, key));
        if removed.is_none() {
            self.forget_entity(lp, id);
        }
    }

    /// A player's blow takes the projectile at `key` out (`hit_shulker_bullet`):
    /// the `noPhysics` write stored for a shulker bullet leaves with it.
    pub(in crate::game::server_side) fn remove_projectile_at(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> Option<Projectile> {
        let id = lp.common.lv.store.base(key)?.id.get();
        let p = lp.common.lv.bodies.projectiles.remove(key)?;
        crate::game::record_departure!(lp.common.lv.dim(), id, p.entity_type(), None);
        self.discard_stored(lp, key);
        self.forget_entity(lp, id);
        Some(p)
    }

    /// Takes `key` out of the level's store; its body column row is the caller's to drop.
    fn discard_stored(&mut self, lp: &mut crate::game::server_side::ServerTurn, key: EntityKey) {
        self.ensure_host_store_scope(lp);
        let Ok(pin) = self
            .server
            .levels
            .0
            .pin_lifetime(lp.common.lv.store.lifetime())
        else {
            return;
        };
        let mut edit = lp
            .common
            .lv
            .store
            .edit_server(self.server.levels.0.directory_mut(), pin);
        edit.remove(key, RemovalReason::Discarded);
        edit.commit();
    }

    /// A command drops an ominous item spawner: its stored `noPhysics` write
    /// leaves with it.
    pub(in crate::game::server_side) fn remove_ominous_spawner(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        if let Some(key) = entity_key_of(&lp.common.lv.store, id)
            && lp.common.lv.bodies.ominous_spawners.remove(key).is_some()
        {
            crate::game::record_departure!(
                lp.common.lv.dim(),
                id,
                "minecraft:ominous_item_spawner",
                None
            );
            self.discard_stored(lp, key);
        }
        self.forget_entity(lp, id);
    }

    /// A command drops one breath cloud: its stored `noPhysics` write leaves
    /// with it.
    pub(in crate::game::server_side) fn remove_breath_cloud(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        if let Some(key) = entity_key_of(&lp.common.lv.store, id) {
            self.discard_cloud(lp, key, id);
        }
        self.forget_entity(lp, id);
    }

    /// One breath cloud leaves the store and its column, announcing the departure.
    #[cfg_attr(not(feature = "state-digest"), allow(unused_variables))]
    fn discard_cloud(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        id: u32,
    ) {
        if lp.common.lv.bodies.clouds.remove(key).is_some() {
            crate::game::record_departure!(
                lp.common.lv.dim(),
                id,
                "minecraft:area_effect_cloud",
                None
            );
            self.discard_stored(lp, key);
        }
    }

    /// Drop every breath cloud the predicate rejects and forget each one's
    /// stored `noPhysics` write (the dragon's flame going).
    #[allow(dead_code)]
    pub(in crate::game::server_side) fn retain_breath_clouds(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut keep: impl FnMut(&sunrise_gameplay_common::game::dragon_common::Breath) -> bool,
    ) {
        let gone: Vec<(EntityKey, u32)> = lp
            .common
            .lv
            .bodies
            .clouds
            .iter()
            .filter(|(_, c)| !keep(c))
            .filter_map(|(key, _)| Some((key, lp.common.lv.store.base(key)?.id.get())))
            .collect();
        for (key, id) in gone {
            self.discard_cloud(lp, key, id);
            self.forget_entity(lp, id);
        }
    }

    /// A breath cloud expiring inside a `retain_mut`: forget its stored
    /// `noPhysics` write and refuse it, in one call.
    pub(in crate::game::server_side) fn forget_expired_cloud(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        self.forget_entity(lp, id);
        false
    }

    /// An ominous item spawner finishing inside a `retain_mut`: forget its
    /// stored `noPhysics` write and refuse it, in one call.
    pub(in crate::game::server_side) fn forget_finished_spawner(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        self.forget_entity(lp, id);
        false
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

#[cfg(test)]
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_gameplay_common::game::SideGame as _;

    fn admit(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
        kind: &str,
        at: sunrise_core::geometry::Vec3,
        insert: impl FnOnce(&mut sunrise_gameplay_common::game::resident_state::LevelBodies, EntityKey),
    ) -> (u32, EntityKey) {
        use sunrise_core::geometry::{Aabb, Vec3};
        use sunrise_sim::store::{
            base::{DEFAULT_MAX_AIR, EntityBase},
            cold::ColdBase,
            entity_store::FamilyBody,
        };
        let id = game.take_entity_id();
        let kind = mod_api::__private::resolved_entity_type_key(kind).unwrap();
        let base = EntityBase::new(
            mod_api::EntityId::new(id).unwrap(),
            kind,
            [0, 0, 0, id as i32],
            at,
            DEFAULT_MAX_AIR,
        );
        let bounds = Aabb::new(at, Vec3::new(at.x + 1.0, at.y + 1.0, at.z + 1.0));
        let body = FamilyBody::for_kind(kind);
        let key = crate::game::server_side::entity_io::admit_loaded_body(
            game,
            lp,
            base,
            ColdBase::new(),
            bounds,
            body,
            &[],
            true,
            insert,
        )
        .unwrap();
        (id, key)
    }

    fn admit_mob(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
        name: &str,
        at: sunrise_core::geometry::Vec3,
    ) -> u32 {
        use sunrise_sim::store::{
            base::{DEFAULT_MAX_AIR, EntityBase},
            cold::ColdBase,
        };
        let kind = game.res.mob_types().get(name).unwrap().clone();
        let mob = sunrise_sim::mobs::Mob::new(kind, 0.0);
        let id = game.take_entity_id();
        let base = EntityBase::new(
            mod_api::EntityId::new(id).unwrap(),
            mob.kind.type_key,
            [0, 0, 0, id as i32],
            at,
            DEFAULT_MAX_AIR,
        );
        game.admit_new_mob(lp, base, ColdBase::new(), mob);
        id
    }

    fn shulker_bullet(at: sunrise_core::geometry::Vec3) -> sunrise_sim::projectiles::Projectile {
        sunrise_sim::projectiles::Projectile::new(
            ProjectileKind::ShulkerBullet {
                target: None,
                dir: None,
                steps: 0,
                delta: [0.0; 3],
            },
            at,
            None,
        )
    }

    #[test]
    #[ignore = "daily"]
    fn no_physics_reads_supported_entities_and_refuses_others() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use mod_api::WorldEpoch;
        use sunrise_core::geometry::Vec3;
        use sunrise_sim::motion::PlayerMotion;
        use sunrise_sim::projectiles::{Projectile, ProjectileKind};
        use sunrise_sim::thrown_trident::ThrownTrident;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                let console_body = Box::new(PlayerMotion::new(game.motion, Vec3::ZERO));
                game.with_console_body(lp, console_body, |game, lp| {
                    crate::game::native_entity_refs::tests::bind_local_player(game, lp, 20, 123);
                    let player = game.entity(lp, 20).unwrap();
                    lp.common.pl.player.as_mut().unwrap().spectator = false;
                    lp.common.pl.player.as_mut().unwrap().local_spectator = false;
                    assert_eq!(player.no_physics(&game.at_ref(lp)), Some(false));
                    lp.common.pl.player.as_mut().unwrap().spectator = true;
                    lp.common.pl.player.as_mut().unwrap().local_spectator = true;
                    assert_eq!(player.no_physics(&game.at_ref(lp)), Some(true));

                    let mob_id = admit_mob(game, lp, "minecraft:vex", Vec3::ZERO);
                    let mob = game.entity(lp, mob_id).unwrap();
                    assert_eq!(mob.no_physics(&game.at_ref(lp)), Some(false));

                    let arrow = Projectile::new(
                        ProjectileKind::Arrow {
                            base_damage: 2.0,
                            critical: false,
                            effect: None,
                        },
                        Vec3::ZERO,
                        None,
                    );
                    let (arrow_id, arrow_key) =
                        admit(game, lp, "minecraft:arrow", Vec3::ZERO, |bodies, key| {
                            bodies.projectiles.insert(key, arrow);
                        });
                    let arrow = game.entity(lp, arrow_id).unwrap();
                    assert_eq!(arrow.no_physics(&game.at_ref(lp)), Some(false));
                    lp.common
                        .lv
                        .bodies
                        .projectiles
                        .get_mut(arrow_key)
                        .unwrap()
                        .arrow
                        .as_mut()
                        .unwrap()
                        .no_physics = true;
                    assert_eq!(arrow.no_physics(&game.at_ref(lp)), Some(true));

                    let (trident_id, trident_key) =
                        admit(game, lp, "minecraft:trident", Vec3::ZERO, |bodies, key| {
                            bodies
                                .tridents
                                .insert(key, ThrownTrident::remote(Vec3::ZERO, 0.0, 0.0));
                        });
                    let trident = game.entity(lp, trident_id).unwrap();
                    assert_eq!(trident.no_physics(&game.at_ref(lp)), Some(false));
                    lp.common
                        .lv
                        .bodies
                        .tridents
                        .get_mut(trident_key)
                        .unwrap()
                        .no_physics = true;
                    assert_eq!(trident.no_physics(&game.at_ref(lp)), Some(true));

                    let snowball = Projectile::new(ProjectileKind::Snowball, Vec3::ZERO, None);
                    let (snowball_id, _) =
                        admit(game, lp, "minecraft:snowball", Vec3::ZERO, |bodies, key| {
                            bodies.projectiles.insert(key, snowball);
                        });
                    let snowball = game.entity(lp, snowball_id).unwrap();
                    assert_eq!(snowball.no_physics(&game.at_ref(lp)), None);

                    let bullet = shulker_bullet(Vec3::ZERO);
                    let (bullet_id, _) = admit(
                        game,
                        lp,
                        "minecraft:shulker_bullet",
                        Vec3::ZERO,
                        |bodies, key| {
                            bodies.projectiles.insert(key, bullet);
                        },
                    );
                    let bullet = game.entity(lp, bullet_id).unwrap();
                    assert_eq!(bullet.no_physics(&game.at_ref(lp)), Some(true));

                    let dragon = sunrise_gameplay_common::game::dragon_common::Dragon::new(
                        Vec3::ZERO,
                        0.0,
                        sunrise_level::random_source::fresh_entity_random(),
                    );
                    let (dragon_id, _) = admit(
                        game,
                        lp,
                        "minecraft:ender_dragon",
                        Vec3::ZERO,
                        |bodies, key| {
                            bodies.dragons.insert(key, dragon);
                        },
                    );
                    let dragon = game.entity(lp, dragon_id).unwrap();
                    assert_eq!(dragon.no_physics(&game.at_ref(lp)), Some(true));

                    let boat = super::super::boats_common::Boat::new("oak".into(), Vec3::ZERO, 0.0);
                    let (boat_id, _) =
                        admit(game, lp, "minecraft:oak_boat", Vec3::ZERO, |bodies, key| {
                            bodies.boats.insert(key, boat);
                        });
                    let boat = game.entity(lp, boat_id).unwrap();
                    assert_eq!(boat.no_physics(&game.at_ref(lp)), None);
                    let stale = EntityRef::new(
                        WorldEpoch::new(mob.epoch().get() + 1),
                        mob.id(),
                        mod_api::Incarnation::ENTITY,
                    );
                    assert_eq!(stale.no_physics(&game.at_ref(lp)), None);
                })
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn no_physics_write_holds_and_covers_the_four_constant_kinds() {
        use super::super::native_entity_refs::tests::with_game;
        use crate::game::commands::OtherEntity;
        use sunrise_core::geometry::Vec3;
        use sunrise_gameplay_common::game::entity::Entity as _;
        use sunrise_items::items::ItemStack;
        use sunrise_sim::entities::ArmorStand;
        use sunrise_sim::motion::PlayerMotion;
        use sunrise_sim::projectiles::Projectile;
        use sunrise_sim::thrown_trident::ThrownTrident;

        with_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                for (x, z) in (-1..=1).flat_map(|x| (-1..=1).map(move |z| (x, z))) {
                    let mut chunk = sunrise_level::chunk::Chunk::empty(x, z);
                    chunk.lit = true;
                    lp.common
                        .lv
                        .world
                        .chunks
                        .insert((x, z), std::sync::Arc::new(chunk));
                }
                let console_body = Box::new(PlayerMotion::new(game.motion, Vec3::ZERO));
                game.with_console_body(lp, console_body, |game, lp| {
                    crate::game::native_entity_refs::tests::bind_local_player(game, lp, 20, 123);
                    let other = OtherEntity {
                        size_answer: None,
                        attachment_lifetime: Default::default(),
                        id: 0,
                        kind: "minecraft:marker".into(),
                        position: Vec3::new(0.5, 64.0, 0.5),
                        yaw: 0.0,
                        pitch: 0.0,
                        interaction: None,
                        knot_check: None,
                    };
                    let (marker_id, _) = admit(
                        game,
                        lp,
                        "minecraft:marker",
                        Vec3::new(0.5, 64.0, 0.5),
                        |bodies, key| {
                            bodies.others.insert(key, other);
                        },
                    );
                    let marker = game.entity(lp, marker_id).unwrap();
                    assert_eq!(marker.no_physics(&game.at_ref(lp)), Some(false));
                    // The write lands, and holds: no tick of the marker's own rewrites it.
                    assert!(marker.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(marker.no_physics(&game.at_ref(lp)), Some(true));
                    for _ in 0..20 {
                        game.tick_mobs(lp).unwrap();
                    }
                    assert_eq!(
                        marker.no_physics(&game.at_ref(lp)),
                        Some(true),
                        "the write did not hold across ticks"
                    );
                    assert!(marker.set_no_physics(&mut game.at(lp), false));
                    assert_eq!(marker.no_physics(&game.at_ref(lp)), Some(false));

                    // A player rewrites the flag from its spectator state every tick.
                    let player = game.entity(lp, 20).unwrap();
                    assert!(!player.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(player.no_physics(&game.at_ref(lp)), Some(false));

                    // An item entity recomputes it from the blocks it is in.
                    game.spawn_item(
                        lp,
                        ItemStack {
                            item: "minecraft:stone".into(),
                            count: 1,
                            damage: 0,
                            extra: None,
                        },
                        [0.0; 3],
                        [0.0; 3],
                        0,
                    );
                    let item_key = lp
                        .common
                        .lv
                        .bodies
                        .items
                        .iter()
                        .next()
                        .map(|(key, _)| key)
                        .unwrap();
                    let item_id = lp.common.lv.store.base(item_key).unwrap().id.get();
                    let item = game.entity(lp, item_id).unwrap();
                    assert!(!item.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(item.no_physics(&game.at_ref(lp)), None);

                    // A vex sets it inside its own tick.
                    let vex_id = admit_mob(game, lp, "minecraft:vex", Vec3::new(0.5, 100.0, 0.5));
                    let vex = game.entity(lp, vex_id).unwrap();
                    assert!(!vex.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(vex.no_physics(&game.at_ref(lp)), Some(false));

                    // A mob that keeps its flag takes the write and holds it.
                    let zombie_id =
                        admit_mob(game, lp, "minecraft:zombie", Vec3::new(1.5, 100.0, 0.5));
                    let zombie = game.entity(lp, zombie_id).unwrap();
                    assert!(zombie.set_no_physics(&mut game.at(lp), true));
                    game.tick_mobs(lp).unwrap();
                    assert_eq!(zombie.no_physics(&game.at_ref(lp)), Some(true));

                    // An arrow and a trident write their synced flag with it.
                    let arrow = Projectile::new(
                        ProjectileKind::Arrow {
                            base_damage: 2.0,
                            critical: false,
                            effect: None,
                        },
                        Vec3::ZERO,
                        None,
                    );
                    let (arrow_id, arrow_key) =
                        admit(game, lp, "minecraft:arrow", Vec3::ZERO, |bodies, key| {
                            bodies.projectiles.insert(key, arrow);
                        });
                    let arrow = game.entity(lp, arrow_id).unwrap();
                    assert!(arrow.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(arrow.no_physics(&game.at_ref(lp)), Some(true));
                    assert!(
                        lp.common
                            .lv
                            .bodies
                            .projectiles
                            .get(arrow_key)
                            .unwrap()
                            .needs_sync
                    );

                    let (trident_id, trident_key) =
                        admit(game, lp, "minecraft:trident", Vec3::ZERO, |bodies, key| {
                            bodies
                                .tridents
                                .insert(key, ThrownTrident::remote(Vec3::ZERO, 0.0, 0.0));
                        });
                    let trident = game.entity(lp, trident_id).unwrap();
                    assert!(trident.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(trident.no_physics(&game.at_ref(lp)), Some(true));
                    assert!(
                        lp.common
                            .lv
                            .bodies
                            .tridents
                            .get(trident_key)
                            .unwrap()
                            .needs_sync
                    );

                    // An armor stand takes it, and recomputes it on a load.
                    let (stand_id, stand_key) = admit(
                        game,
                        lp,
                        "minecraft:armor_stand",
                        Vec3::ZERO,
                        |bodies, key| {
                            bodies
                                .armor_stands
                                .insert(key, ArmorStand::new(Vec3::ZERO, 0.0));
                        },
                    );
                    let stand = game.entity(lp, stand_id).unwrap();
                    assert!(stand.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(stand.no_physics(&game.at_ref(lp)), Some(true));
                    let saved = sunrise_sim::entity_nbt::armor_stand_to_nbt(
                        lp.common.lv.bodies.armor_stands.get(stand_key).unwrap(),
                        lp.common.lv.store.base(stand_key).unwrap(),
                        None,
                        &Default::default(),
                    );
                    let loaded = sunrise_sim::entity_nbt::armor_stand_from_nbt(&saved).unwrap();
                    assert!(
                        !loaded.0.no_physics(None),
                        "a stand recomputes the flag on load"
                    );

                    // A shulker bullet and the dragon read a constant `true` before;
                    // now their write lands and the read answers it.
                    let bullet = shulker_bullet(Vec3::ZERO);
                    let (bullet_id, _) = admit(
                        game,
                        lp,
                        "minecraft:shulker_bullet",
                        Vec3::ZERO,
                        |bodies, key| {
                            bodies.projectiles.insert(key, bullet);
                        },
                    );
                    let bullet = game.entity(lp, bullet_id).unwrap();
                    assert_eq!(bullet.no_physics(&game.at_ref(lp)), Some(true));
                    assert!(bullet.set_no_physics(&mut game.at(lp), false));
                    assert_eq!(bullet.no_physics(&game.at_ref(lp)), Some(false));
                    assert!(bullet.set_no_physics(&mut game.at(lp), true));
                    assert_eq!(bullet.no_physics(&game.at_ref(lp)), Some(true));

                    let dragon = sunrise_gameplay_common::game::dragon_common::Dragon::new(
                        Vec3::ZERO,
                        0.0,
                        sunrise_level::random_source::fresh_entity_random(),
                    );
                    let (dragon_id, _) = admit(
                        game,
                        lp,
                        "minecraft:ender_dragon",
                        Vec3::ZERO,
                        |bodies, key| {
                            bodies.dragons.insert(key, dragon);
                        },
                    );
                    let dragon = game.entity(lp, dragon_id).unwrap();
                    assert_eq!(dragon.no_physics(&game.at_ref(lp)), Some(true));
                    assert!(dragon.set_no_physics(&mut game.at(lp), false));
                    assert_eq!(dragon.no_physics(&game.at_ref(lp)), Some(false));
                })
            });
        });
    }

    /// The write is what the movement code reads, not only the read-back: a
    /// shulker's lid (`piston_push::lid_push`, the gate that asks
    /// `Entity::no_physics`) pushes a bullet whose flag a mod cleared and
    /// spares one left at the kind's default `true`.
    #[test]
    #[ignore = "daily"]
    fn a_mod_cleared_no_physics_shulker_bullet_is_pushed_by_a_shulker_lid() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::{Aabb, Vec3};
        use sunrise_gameplay_common::game::piston_push::Lid;

        let bullet = |game: &mut crate::game::ServerGame<'_>,
                      lp: &mut crate::game::server_side::ServerTurn,
                      at: Vec3| {
            let bullet = shulker_bullet(at);
            admit(game, lp, "minecraft:shulker_bullet", at, |bodies, key| {
                bodies.projectiles.insert(key, bullet);
            })
        };

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let shulker =
                    admit_mob(game, lp, "minecraft:shulker", Vec3::new(24.0, 200.0, 24.0));
                let (cleared, cleared_key) = bullet(game, lp, Vec3::new(10.5, 200.0, 10.5));
                let (_, left_alone_key) = bullet(game, lp, Vec3::new(13.5, 200.0, 10.5));
                let handle = game.entity(lp, cleared).expect("the bullet handle");
                assert!(handle.set_no_physics(&mut game.at(lp), false));
                assert_eq!(handle.no_physics(&game.at_ref(lp)), Some(false));

                let area = Aabb::new(Vec3::new(9.0, 200.0, 9.0), Vec3::new(15.0, 201.0, 12.0));
                game.lid_push(lp, Lid::Shulker(shulker), area, Vec3::new(0.0, 0.25, 0.0));
                let y = |key: EntityKey| {
                    lp.common
                        .lv
                        .store
                        .base(key)
                        .expect("the bullet")
                        .position()
                        .y
                };
                assert_eq!(
                    y(cleared_key),
                    200.25,
                    "a cleared flag lets a shulker's lid push the bullet"
                );
                assert_eq!(
                    y(left_alone_key),
                    200.0,
                    "a bullet left at its default noPhysics is spared"
                );
            });
        });
    }

    /// The stored value leaves the world with its entity: a projectile unloaded
    /// with its chunk is removed without `forget_entity` on the removal path,
    /// so the sweep has to drop the entry itself.
    #[test]
    #[ignore = "daily"]
    fn no_physics_entry_is_cleared_when_the_bullet_leaves_with_its_chunk() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use std::collections::HashSet;
        use sunrise_core::geometry::Vec3;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let at = Vec3::new(4.5, 200.0, 4.5);
                let bullet = shulker_bullet(at);
                let (id, _) = admit(game, lp, "minecraft:shulker_bullet", at, |bodies, key| {
                    bodies.projectiles.insert(key, bullet);
                });
                let bullet = game.entity(lp, id).expect("the bullet handle");
                assert!(bullet.set_no_physics(&mut game.at(lp), false));
                assert!(lp.common.lv.persist.no_physics.contains_key(&id));

                let _ = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
                assert!(
                    !lp.common.lv.persist.no_physics.contains_key(&id),
                    "the entry left with its entity"
                );
            });
        });
    }

    /// `/kill` (and the native discard that shares `kill_target_in_level`)
    /// takes a shulker bullet out of its list: the `noPhysics` write stored
    /// for it has to leave with it.
    #[test]
    #[ignore = "daily"]
    fn no_physics_entry_is_cleared_when_a_command_kills_a_shulker_bullet() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::Vec3;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let at = Vec3::new(4.5, 200.0, 4.5);
                let bullet = shulker_bullet(at);
                let (id, key) = admit(game, lp, "minecraft:shulker_bullet", at, |bodies, key| {
                    bodies.projectiles.insert(key, bullet);
                });
                let bullet = game.entity(lp, id).expect("the bullet handle");
                assert!(bullet.set_no_physics(&mut game.at(lp), false));
                assert!(lp.common.lv.persist.no_physics.contains_key(&id));

                game.set_allow_commands(true);
                assert!(
                    game.run_command(lp, "kill @e[type=minecraft:shulker_bullet]"),
                    "the command found and removed the bullet"
                );
                assert!(!lp.common.lv.bodies.projectiles.contains(key));
                assert!(
                    !lp.common.lv.persist.no_physics.contains_key(&id),
                    "the entry left with the entity the command killed"
                );
            });
        });
    }

    /// A player's blow removes a shulker bullet (`hit_shulker_bullet`): the
    /// `noPhysics` write stored for it has to leave with it.
    #[test]
    #[ignore = "daily"]
    fn no_physics_entry_is_cleared_when_a_players_blow_removes_a_shulker_bullet() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::Vec3;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let at = Vec3::new(4.5, 200.0, 4.5);
                let bullet = shulker_bullet(at);
                let (id, key) = admit(game, lp, "minecraft:shulker_bullet", at, |bodies, key| {
                    bodies.projectiles.insert(key, bullet);
                });
                let bullet = game.entity(lp, id).expect("the bullet handle");
                assert!(bullet.set_no_physics(&mut game.at(lp), false));
                assert!(lp.common.lv.persist.no_physics.contains_key(&id));

                game.hit_shulker_bullet(lp, key);
                assert!(!lp.common.lv.bodies.projectiles.contains(key));
                assert!(
                    !lp.common.lv.persist.no_physics.contains_key(&id),
                    "the entry left with the bullet the player's blow removed"
                );
            });
        });
    }

    /// An ominous item spawner that finishes its countdown is taken away by
    /// `tick_ominous_item_spawners`: its entry goes with it.
    #[test]
    #[ignore = "daily"]
    fn no_physics_entry_is_cleared_when_an_ominous_item_spawner_finishes() {
        use super::super::native_entity_refs::tests::with_game;
        use sunrise_items::items::ItemStack;

        with_game(|game| {
            game.with_turn(|game, lp| {
                game.add_ominous_item_spawner(
                    lp,
                    ItemStack::new("minecraft:air", 1),
                    [4.5, 200.0, 4.5],
                    1,
                );
                let key = lp
                    .common
                    .lv
                    .bodies
                    .ominous_spawners
                    .iter()
                    .next()
                    .map(|(key, _)| key)
                    .unwrap();
                let id = lp.common.lv.store.base(key).unwrap().id.get();
                lp.common.lv.persist.no_physics.insert(id, false);
                assert!(lp.common.lv.persist.no_physics.contains_key(&id));

                game.tick_ominous_spawner_body(lp, key).unwrap();
                assert!(
                    !lp.common.lv.bodies.ominous_spawners.contains(key),
                    "the spawner finished"
                );
                assert!(
                    !lp.common.lv.persist.no_physics.contains_key(&id),
                    "the entry left with the spawner that finished"
                );
            });
        });
    }

    /// A breath cloud that runs out of time is taken away by `tick_breath`,
    /// not by a command: its entry goes with it.
    #[test]
    #[ignore = "daily"]
    fn no_physics_entry_is_cleared_when_a_breath_cloud_expires() {
        use super::super::native_entity_refs::tests::with_game;
        use sunrise_gameplay_common::game::dragon_common::Breath;

        with_game(|game| {
            game.with_turn(|game, lp| {
                let cloud = Breath {
                    attachment_lifetime: Default::default(),
                    at: [0.0, 80.0, 0.0],
                    motion: [0.0; 3],
                    fall_distance: 0.0,
                    fire_ticks: 0,
                    first_tick: true,
                    radius: 3.0,
                    age: 20,
                    duration: 1,
                    from_dragon: false,
                    victims: Vec::new(),
                    potion: None,
                };
                let (id, key) = admit(
                    game,
                    lp,
                    "minecraft:area_effect_cloud",
                    sunrise_core::geometry::Vec3::new(0.0, 80.0, 0.0),
                    |bodies, key| {
                        bodies.clouds.insert(key, cloud);
                    },
                );
                lp.common.lv.persist.no_physics.insert(id, false);
                assert!(lp.common.lv.persist.no_physics.contains_key(&id));

                game.tick_breath(lp);
                assert!(
                    !lp.common.lv.bodies.clouds.contains(key),
                    "the cloud expired"
                );
                assert!(
                    !lp.common.lv.persist.no_physics.contains_key(&id),
                    "the entry left with the cloud that expired"
                );
            });
        });
    }

    /// Leaving the flaming phase removes the dragon's flame cloud
    /// (`end_dragon_flame`): its entry leaves with it too.
    #[test]
    #[ignore = "daily"]
    fn no_physics_entry_is_cleared_when_the_dragons_flame_is_removed() {
        use super::super::native_entity_refs::tests::with_game;
        use sunrise_core::geometry::Vec3;
        use sunrise_gameplay_common::game::dragon_common::{Breath, Dragon};

        with_game(|game| {
            game.with_turn(|game, lp| {
                let dragon = Dragon::new(
                    Vec3::ZERO,
                    0.0,
                    sunrise_level::random_source::fresh_entity_random(),
                );
                let (_, dragon_key) = admit(
                    game,
                    lp,
                    "minecraft:ender_dragon",
                    Vec3::ZERO,
                    |bodies, key| {
                        bodies.dragons.insert(key, dragon);
                    },
                );
                let cloud = Breath {
                    attachment_lifetime: Default::default(),
                    at: [0.0, 80.0, 0.0],
                    motion: [0.0; 3],
                    fall_distance: 0.0,
                    fire_ticks: 0,
                    first_tick: true,
                    radius: 3.0,
                    age: 0,
                    duration: 600,
                    from_dragon: true,
                    victims: Vec::new(),
                    potion: None,
                };
                let (id, key) = admit(
                    game,
                    lp,
                    "minecraft:area_effect_cloud",
                    Vec3::new(0.0, 80.0, 0.0),
                    |bodies, key| {
                        bodies.clouds.insert(key, cloud);
                    },
                );
                lp.common.lv.persist.no_physics.insert(id, false);
                assert!(lp.common.lv.persist.no_physics.contains_key(&id));

                lp.common
                    .lv
                    .bodies
                    .dragons
                    .get_mut(dragon_key)
                    .unwrap()
                    .flame_ended = true;
                game.tick_breath(lp);
                assert!(
                    !lp.common.lv.bodies.clouds.contains(key),
                    "the flame cloud is gone"
                );
                assert!(
                    !lp.common.lv.persist.no_physics.contains_key(&id),
                    "the entry left with the flame cloud"
                );
            });
        });
    }
}
