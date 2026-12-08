//! Read-only saves of materialised client entities; family encoders also serve the server save paths.
use crate::game::{
    ClientGame,
    client_side::{remote_client::Remote, text_displays::Shows},
};
use mod_api::{Compound, EntityId, EntityRef};
use sunrise_core::{geometry::Vec3, nbt::Tag};
use sunrise_gameplay_common::game::{
    commands_common::Target, dragon_common::Breath, general::general_type_catalog,
    interactions_common::InteractionState, potions_common::area_effect_cloud_to_nbt,
    tables::GameItems as _,
};
use sunrise_items::{item_nbt::item_to_nbt, items::ItemStack};
use sunrise_sim::{
    entity_nbt::{self, Base, EntityTagWriter, MobSave},
    lan::playerdata::uuid_ints,
    mobs::leash::{self, Holder},
    store::{entity_store::FamilyBody, occupant::ClientOccupant},
};

impl ClientGame<'_> {
    pub(in crate::game) fn entity_client_nbt(
        &self,
        lp: &crate::game::ClientTurn,
        entity: EntityRef,
    ) -> Option<Compound> {
        let (remote, _) = self.native_client_entity_context(entity).ok()?;
        let target = self.native_client_entity_target(lp, entity);
        let mut tag = self.client_entity_own_nbt(lp, remote, entity.id().get(), target)?;
        // Match ServerGame::entity_tag_in_level by omitting Passengers for these targets.
        if !matches!(
            target,
            Some(
                Target::Player
                    | Target::Guest(_)
                    | Target::Hook(_)
                    | Target::DragonPart(_)
                    | Target::General(_)
            )
        ) {
            let mut game = self;
            entity_nbt::write_passenger_tree(
                &mut game,
                &mut tag,
                entity.id().get(),
                |game, vehicle| {
                    let Some(vehicle_key) = EntityId::new(vehicle)
                        .and_then(|wire| game.client.replicas.key_by_wire(wire))
                    else {
                        return Vec::new();
                    };
                    let riding = game.client.replica_store.view().riding();
                    let mut seats: Vec<_> = riding
                        .passengers_of(ClientOccupant(vehicle_key))
                        .iter()
                        .filter_map(|rider| {
                            let wire = game.client.replicas.wire_of_key(rider.0)?;
                            Some((wire.get(), riding.seat_of(*rider)?))
                        })
                        .collect();
                    seats.sort_unstable_by_key(|&(_, index)| index);
                    seats.into_iter().map(|(id, _)| id).collect()
                },
                |game, id| {
                    let rider = game.client_entity_ref_by_wire(id)?;
                    let target = game.native_client_entity_target(lp, rider)?;
                    // Server put_passengers_for writes only mob and saved general rows.
                    match target {
                        Target::Mob(_) => {}
                        Target::General(_) => {
                            let row = game.native_client_general(rider)?;
                            if general_type_catalog().save_policy(row.type_slot)
                                == mod_api::GeneralSavePolicy::NoSave
                            {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                    game.client_entity_own_nbt(lp, remote, id, Some(target))
                },
            );
        }
        let Tag::Compound(mut fields) = tag else {
            return None;
        };
        fields.remove(&"id".into());
        Some(fields)
    }

    fn client_entity_own_nbt(
        &self,
        lp: &crate::game::ClientTurn,
        remote: &Remote,
        id: u32,
        target: Option<Target>,
    ) -> Option<Tag> {
        let wire_id = id as i32;
        if wire_id == remote.entity_id
            || matches!(
                target,
                Some(Target::Player | Target::Guest(_) | Target::DragonPart(_) | Target::Hook(_))
            )
        {
            return None;
        }
        let c = &self.common;
        let tracked = remote.entities.get(&wire_id);
        let kind = tracked.map(|t| t.kind.as_str());
        if kind == Some("minecraft:player") {
            return None;
        }
        let key = self.client.replicas.key_by_wire(EntityId::new(id)?)?;
        let uuid = match remote.general.rows.get(&wire_id) {
            Some(row) => uuid_ints(row.uuid),
            None => uuid_ints(self.client.replica_store.base(key)?.uuid_u128()),
        };
        let items = self.items();
        let registry = c.pack.assets.registry;
        let stored_uuid = |id: u32| lp.common.lv.persist.uuids.get(&id).copied();
        let holder_tag = |holder| {
            leash::to_nbt(
                holder,
                match holder {
                    Holder::Mob(id) | Holder::Boat(id) => stored_uuid(id),
                    Holder::Player => Some(uuid_ints(remote.profile)),
                    Holder::Knot(_) => None,
                },
            )
        };

        let mut tag = match target {
            Some(Target::Mob(_)) => {
                let m = lp.common.lv.bodies.mobs.get(key)?;
                let base = self.client.replica_store.base(key)?;
                let mut out = EntityTagWriter::new(None);
                if let Some(value) = m.extra.leash.and_then(holder_tag) {
                    out.insert("leash".into(), value);
                }
                entity_nbt::write_mob(
                    m,
                    base,
                    &mut out,
                    Some(registry),
                    stored_uuid,
                    items,
                    MobSave {
                        include_id: true,
                        game_time: self.level_data.game_time,
                        variants: Some(self.world_variants()),
                    },
                );
                out.finish()
            }
            Some(Target::Stand(_)) => entity_nbt::armor_stand_to_nbt(
                lp.common.lv.bodies.armor_stands.get(key)?,
                self.client.replica_store.base(key)?,
                None,
                items,
            ),
            Some(Target::Frame(_)) => entity_nbt::item_frame_to_nbt(
                lp.common.lv.bodies.item_frames.get(key)?,
                uuid,
                None,
                items,
            ),
            Some(Target::Painting(_)) => {
                entity_nbt::painting_to_nbt(lp.common.lv.bodies.paintings.get(key)?, uuid, None)
            }
            Some(Target::Item(_)) => entity_nbt::item_entity_to_nbt(
                lp.common.lv.bodies.items.get(key)?,
                self.client.replica_store.base(key)?,
                None,
                items,
            ),
            Some(Target::Boat(_)) => {
                let b = lp.common.lv.bodies.boats.get(key)?;
                let raw = b
                    .leash
                    .and_then(holder_tag)
                    .map(|v| Tag::compound([("leash", v)]));
                b.to_nbt(self.client.replica_store.base(key)?, raw.as_ref(), items)
            }
            Some(Target::Cart(_)) => {
                let base = self.client.replica_store.base(key)?;
                lp.common.lv.bodies.carts.get(key)?.to_nbt(
                    (base.position(), base.velocity),
                    uuid,
                    None,
                    items,
                )
            }
            Some(Target::Orb(_)) => entity_nbt::orb_to_nbt(
                lp.common.lv.bodies.orbs.get(key)?,
                self.client.replica_store.base(key)?,
            ),
            Some(Target::Projectile(_)) => {
                let p = lp.common.lv.bodies.projectiles.get(key)?;
                let base = self.client.replica_store.base(key)?;
                let block = p
                    .arrow
                    .as_ref()
                    .and_then(|a| a.last_state)
                    .map(|s| c.state_to_nbt(s));
                let owner = p
                    .owner_ref
                    .map(|owner| sunrise_sim::store::base::u128_to_uuid(owner.uuid()));
                entity_nbt::arrow_to_nbt(p, base, owner, block, None, items)
                    .or_else(|| entity_nbt::fireball_to_nbt(p, base, owner, None, items))
                    .or_else(|| entity_nbt::throwable_to_nbt(p, base, owner, None, items))
                    .or_else(|| entity_nbt::spit_or_bullet_to_nbt(p, base, owner, None, None))?
            }
            Some(Target::Trident(_)) => {
                let t = lp.common.lv.bodies.tridents.get(key)?;
                let base = self.client.replica_store.base(key)?;
                let mut tag = t.to_nbt(
                    uuid,
                    (base.position(), base.velocity),
                    registry,
                    None,
                    items,
                );
                if let Some(owner) = stored_uuid(t.owner).or_else(|| {
                    (t.owner as i32 == remote.entity_id).then(|| uuid_ints(remote.profile))
                }) && let Tag::Compound(fields) = &mut tag
                {
                    fields.insert("Owner".into(), Tag::IntArray(owner.to_vec()));
                }
                tag
            }
            Some(Target::Rocket(_)) => {
                let base = self.client.replica_store.base(key)?;
                lp.common.lv.bodies.rockets.get(key)?.to_nbt(
                    uuid,
                    (base.position(), base.velocity),
                    None,
                    None,
                    items,
                )
            }
            Some(Target::Tnt(_)) => {
                let t = lp.common.lv.bodies.tnts.get(key)?;
                let b = self.client.replica_store.base(key)?;
                entity_nbt::tnt_to_nbt(
                    b.position(),
                    b.velocity,
                    t.ground.on_ground,
                    b.fall_distance,
                    t.fuse,
                    t.power,
                    t.block_state_nbt(registry),
                    t.rotation,
                    uuid,
                    None,
                    None,
                )
            }
            Some(Target::Falling(_)) => {
                let f = lp.common.lv.bodies.falling.get(key)?;
                let b = self.client.replica_store.base(key)?;
                let mut tag = entity_nbt::falling_block_to_nbt(
                    c.state_to_nbt(f.state),
                    b.position(),
                    b.velocity,
                    f.age,
                    f.drop_item,
                    f.damage,
                    b.fall_distance,
                    f.ground.on_ground,
                    f.rotation,
                    uuid,
                );
                if let Tag::Compound(fields) = &mut tag {
                    fields.insert("Fire".into(), Tag::Short(b.fire_ticks as i16));
                }
                tag
            }
            Some(Target::Fangs(_)) => {
                let f = lp.common.lv.bodies.fangs.get(key)?;
                let b = self.client.replica_store.base(key)?;
                entity_nbt::evoker_fangs_to_nbt(
                    b.position(),
                    b.velocity,
                    b.fire_ticks,
                    b.yaw,
                    f.warmup,
                    stored_uuid(f.owner),
                    uuid,
                    None,
                )
            }
            Some(Target::Crystal(_)) => lp.common.lv.bodies.crystals.get(key)?.to_nbt(uuid, None),
            Some(Target::Dragon(_)) => lp
                .common
                .lv
                .bodies
                .dragons
                .get(key)?
                .to_nbt(uuid, None, items),
            Some(Target::Cushion(_)) => entity_nbt::cushion_to_nbt(
                lp.common.lv.bodies.cushions.get(key)?,
                self.client.replica_store.base(key)?,
                None,
            ),
            Some(Target::Spawner(_)) => {
                let s = lp.common.lv.bodies.ominous_spawners.get(key)?;
                let b = self.client.replica_store.base(key)?;
                entity_nbt::ominous_item_spawner_to_nbt(
                    &s.item,
                    b.position(),
                    s.spawn_item_after,
                    b.fire_ticks,
                    uuid,
                    None,
                    items,
                )
            }
            Some(Target::Cloud(_)) => {
                area_effect_cloud_to_nbt(lp.common.lv.bodies.clouds.get(key)?, uuid, None)
            }
            Some(Target::General(_)) => {
                let row = remote.general.rows.get(&wire_id)?;
                entity_nbt::entity_base_tag(
                    row.kind(),
                    vec3(row.position),
                    Vec3::ZERO,
                    row.rotation,
                    uuid,
                    None,
                )
            }
            Some(Target::Other(_)) => {
                let i = self.client.interactions.get(&wire_id)?;
                let mut out = EntityTagWriter::new(None);
                Base {
                    id: "minecraft:interaction",
                    uuid,
                    position: i.position,
                    motion: Vec3::ZERO,
                    rotation: [i.yaw, i.pitch],
                    on_ground: false,
                    fall_distance: 0.0,
                }
                .write(&mut out, true);
                InteractionState {
                    width: i.width,
                    height: i.height,
                    response: i.response,
                    attack: None,
                    interaction: None,
                }
                .write(&mut out);
                out.finish()
            }
            Some(Target::Knot(_)) | None => {
                // These families use specialised client stores instead of a shared Target.
                let t = tracked?;
                let rotation = [t.yaw, t.pitch];
                match t.kind.as_str() {
                    kind if Shows::from_kind(kind).is_some() => {
                        let display = self.client.text_displays.0.get(&wire_id)?;
                        let mut tag = entity_nbt::entity_base_tag(
                            kind,
                            vec3(display.position().to_array()),
                            Vec3::ZERO,
                            display.rotation,
                            uuid,
                            None,
                        );
                        let body = self
                            .client
                            .replica_store
                            .body(key)
                            .and_then(FamilyBody::display_body)?;
                        display.write_nbt(&mut tag, body, registry, items);
                        tag
                    }
                    "minecraft:area_effect_cloud" => {
                        let cloud = self.client.remote_clouds.iter().find(|e| e.id == id)?;
                        // The synced particle is the rendered particle, not the saved custom
                        // particle or potion contents which produced it on the server.
                        area_effect_cloud_to_nbt(
                            &Breath {
                                attachment_lifetime: Default::default(),
                                at: cloud.at,
                                motion: [0.0; 3],
                                fall_distance: 0.0,
                                fire_ticks: 0,
                                first_tick: t.tick_count == 0,
                                radius: cloud.radius,
                                age: t.tick_count,
                                duration: -1,
                                from_dragon: false,
                                victims: Vec::new(),
                                potion: None,
                            },
                            uuid,
                            None,
                        )
                    }
                    "minecraft:eye_of_ender" => {
                        let b = self.client.replica_store.base(key)?;
                        let mut tag = entity_nbt::entity_base_tag(
                            &t.kind,
                            b.position(),
                            b.velocity,
                            rotation,
                            uuid,
                            None,
                        );
                        if let Tag::Compound(fields) = &mut tag {
                            fields.insert(
                                "Item".into(),
                                item_to_nbt(&ItemStack::new("minecraft:ender_eye", 1), items),
                            );
                        }
                        tag
                    }
                    "minecraft:leash_knot" => {
                        let block = *self.client.remote_knots.get(&id)?;
                        let at = leash::knot_state(block).position;
                        entity_nbt::entity_base_tag(&t.kind, at, Vec3::ZERO, rotation, uuid, None)
                    }
                    _ => return None,
                }
            }
            Some(
                Target::Player
                | Target::Guest(_)
                | Target::DragonPart(_)
                | Target::Hook(_)
                | Target::Bolt(_),
            ) => {
                return None;
            }
        };

        if let Tag::Compound(fields) = &mut tag {
            // Pose is not saved; shared fire/glow bits are not Fire, Glowing or HasVisualFire.
            if let Some(b) = self.client.replica_store.base(key) {
                let synced = b.synced();
                fields.insert("Air".into(), Tag::Short(synced.air as i16));
                if let Some(name) = self
                    .client
                    .replica_store
                    .cold(key)
                    .and_then(|cold| cold.custom_name.as_deref())
                {
                    fields.insert("CustomName".into(), name.clone());
                }
                for (name, on) in [
                    ("CustomNameVisible", synced.custom_name_visible()),
                    ("Silent", synced.silent()),
                    ("NoGravity", synced.no_gravity()),
                ] {
                    if on {
                        fields.insert(name.into(), Tag::Byte(1));
                    }
                }
                if synced.ticks_frozen > 0 {
                    fields.insert("TicksFrozen".into(), Tag::Int(synced.ticks_frozen));
                }
            }
            // Entity.saveWithoutId writes the vehicle's horizontal position for a rider.
            let vehicle = self
                .client
                .replica_store
                .view()
                .riding()
                .vehicle_of(ClientOccupant(key))
                .and_then(|vehicle| self.client.replicas.wire_of_key(vehicle.0))
                .map(|wire| wire.get());
            if let Some(vehicle) = vehicle {
                let position = if vehicle as i32 == remote.entity_id {
                    lp.common
                        .pl
                        .player
                        .as_ref()
                        .map(|p| [p.position.x, p.position.y, p.position.z])
                } else {
                    self.remote_simulated_entity_position(lp, vehicle as i32)
                };
                if let Some([x, _, z]) = position
                    && let Some(Tag::List(pos)) = fields.get_mut(&"Pos".into())
                    && let [px, _, pz] = pos.as_mut_slice()
                {
                    *px = Tag::Double(x.to_bits());
                    *pz = Tag::Double(z.to_bits());
                }
            }
        }
        Some(tag)
    }
}

fn vec3([x, y, z]: [f64; 3]) -> Vec3 {
    Vec3::new(x, y, z)
}
