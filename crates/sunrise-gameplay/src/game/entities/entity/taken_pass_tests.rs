use mod_api::{EntityRef, WorldEpoch};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use sunrise_mod_runtime::attachments::{
    AttachmentRegistration, AttachmentType, Attachments, HasAttachmentLifetime, Holder,
    index::AttachmentIndex,
};
use sunrise_sim::join_seq::JoinList;

use std::cell::Cell;

type Spawn = fn(&mut crate::game::ServerGame<'_>, &mut crate::game::server_side::ServerTurn);
thread_local! {
    static AFTER_TAKE: Cell<Option<Spawn>> = const { Cell::new(None) };
}

pub fn with_spawn(spawn: Spawn, tick: impl FnOnce()) {
    assert!(AFTER_TAKE.replace(Some(spawn)).is_none());
    tick();
    assert!(AFTER_TAKE.take().is_none(), "tick did not lift its batch");
}

pub fn after_take(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
) {
    if let Some(spawn) = AFTER_TAKE.take() {
        spawn(game, lp);
    }
}

pub struct ScratchDirectory(pub std::path::PathBuf);

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run each fixture's complete setup and actual action in both dimensions.
pub fn in_both_dimensions(
    mut test: impl FnMut(
        &mut crate::game::ServerGame<'_>,
        &mut crate::game::server_side::ServerTurn,
        &PassBalance,
    ),
) {
    for dimension in [
        sunrise_gameplay_common::game::Dim::Overworld,
        sunrise_gameplay_common::game::Dim::Nether,
    ] {
        // with_game isolates the initial SaveDir; newly opened dimensions use
        // world_root instead. Keep that root alive until the Game is dropped.
        let root = ScratchDirectory(std::env::temp_dir().join(format!(
            "sunrise-caller-balance-{}-{:?}-{dimension:?}",
            std::process::id(),
            std::thread::current().id()
        )));
        crate::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                game.server.session.install_fixture_root(root.0.clone());
                game.set_root_dim(lp, dimension).unwrap();
                use sunrise_sim::join_seq::residency::{Kind, Owner};
                let balance = PassBalance {
                    journal: game
                        .resident_entities
                        .table
                        .borrow()
                        .producer()
                        .observe_structural_events(),
                    owner: Owner {
                        dimension: lp.common.lv.dim().key(),
                        kind: Kind::Mob,
                    },
                };
                test(game, lp, &balance);
                balance.assert_parked(game, lp);
                assert_eq!(
                    lp.common.lv.dim(),
                    dimension,
                    "fixture changed the selected dimension"
                );
            })
        });
    }
}

pub struct PassBalance {
    journal: sunrise_sim::join_seq::residency::Journal,
    owner: sunrise_sim::join_seq::residency::Owner,
}
impl PassBalance {
    pub fn drain_balanced(&self) -> usize {
        use sunrise_sim::join_seq::residency::Change;
        let mut events = Vec::new();
        self.journal.drain_into(&mut events);
        let mut depth = 0usize;
        let mut lifts = 0;
        for event in events {
            if event.owner != self.owner {
                continue;
            }
            match event.change {
                Change::Lifted => {
                    depth += 1;
                    lifts += 1;
                }
                Change::Restored => depth = depth.checked_sub(1).expect("restore without lift"),
                _ => {}
            }
        }
        assert_eq!(depth, 0, "actual caller abandoned a lifted pass");
        lifts
    }
    fn assert_parked(
        &self,
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let home = lp.common.lv.dim();
        let away = match home {
            sunrise_gameplay_common::game::Dim::Overworld => {
                sunrise_gameplay_common::game::Dim::Nether
            }
            _ => sunrise_gameplay_common::game::Dim::Overworld,
        };
        game.set_root_dim(lp, away).unwrap();
        self.drain_balanced();
        game.set_root_dim(lp, home).unwrap();
    }
}

/// Inject a nested spawn into an actual lifted mob operation, then exercise the
/// next real entity pass with just that new owner so the caller's other state
/// remains available for its own assertions.
pub fn assert_mob_spawn_survives(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
    balance: &PassBalance,
    action: impl FnOnce(&mut crate::game::ServerGame<'_>, &mut crate::game::server_side::ServerTurn),
) {
    const SPAWNED: u32 = 1_900_000_000;
    fn spawn(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
        let mut mob = sunrise_sim::mobs::Mob::new(
            SPAWNED,
            kind,
            sunrise_core::geometry::Vec3::new(0.5, 80.0, 0.5),
            0.0,
        );
        mob.no_ai = true;
        lp.common.lv.entities.mobs.push(mob);
    }
    balance.drain_balanced();
    let mut expected: Vec<_> = lp
        .common
        .lv
        .entities
        .mobs
        .iter()
        .map(|mob| (mob.core.id, mob.core.join))
        .collect();
    with_spawn(spawn, || action(game, lp));
    assert!(
        balance.drain_balanced() > 0,
        "actual caller did not emit its lift"
    );
    let index = lp
        .common
        .lv
        .entities
        .mobs
        .iter()
        .position(|m| m.core.id == SPAWNED)
        .expect("nested spawn was dropped");
    assert_eq!(
        lp.common.lv.entities.mobs[index].age, 0,
        "spawn ticked in the current pass"
    );
    let join = lp.common.lv.entities.mobs[index].core.join;
    expected.push((SPAWNED, join));
    assert_eq!(
        lp.common
            .lv
            .entities
            .mobs
            .iter()
            .map(|mob| (mob.core.id, mob.core.join))
            .collect::<Vec<_>>(),
        expected,
        "caller changed survivor identity or spawn admission order"
    );
    let mut original = lp.common.lv.entities.mobs.lift();
    let spawned = original.extract(join).unwrap();
    lp.common.lv.entities.mobs.push(spawned);
    if !lp.common.lv.world.chunks.contains_key(&(0, 0)) {
        lp.common.lv.world.chunks.insert(
            (0, 0),
            std::sync::Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)),
        );
    }
    game.tick_creature_entities(lp).unwrap();
    assert_eq!(lp.common.lv.entities.mobs[0].core.id, SPAWNED);
    assert_eq!(lp.common.lv.entities.mobs[0].core.join, join);
    assert_eq!(
        lp.common.lv.entities.mobs[0].age, 1,
        "spawn missed the next entity pass"
    );
    lp.common.lv.entities.mobs.clear();
    lp.common.lv.entities.mobs.restore(
        original,
        sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst,
    );
    balance.assert_parked(game, lp);
}

/// Check a real player/guest projectile pickup pass and the next server flight pass.
pub fn assert_projectile_spawn_survives(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
    action: impl FnOnce(&mut crate::game::ServerGame<'_>, &mut crate::game::server_side::ServerTurn),
) {
    const ID: u32 = 1_900_000_002;
    fn spawn(
        _game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let mut p = sunrise_sim::projectiles::Projectile::new(
            sunrise_sim::projectiles::ProjectileKind::Egg,
            sunrise_core::geometry::Vec3::new(3.5, 80.0, 3.5),
            None,
        );
        p.core.id = ID;
        lp.common.lv.entities.projectiles.push(p);
    }
    let mut expected: Vec<_> = lp
        .common
        .lv
        .entities
        .projectiles
        .iter()
        .filter(|p| p.core.id != 72)
        .map(|p| (p.core.id, p.core.join))
        .collect();
    with_spawn(spawn, || action(game, lp));
    let p = lp
        .common
        .lv
        .entities
        .projectiles
        .iter()
        .find(|p| p.core.id == ID)
        .expect("pickup dropped a nested projectile");
    assert_eq!(p.age, 0);
    let join = p.core.join;
    expected.push((ID, join));
    assert_eq!(
        lp.common
            .lv
            .entities
            .projectiles
            .iter()
            .map(|p| (p.core.id, p.core.join))
            .collect::<Vec<_>>(),
        expected
    );
    let mut original = lp.common.lv.entities.projectiles.lift();
    lp.common
        .lv
        .entities
        .projectiles
        .push(original.extract(join).unwrap());
    game.tick_projectiles(lp).unwrap();
    assert_eq!(lp.common.lv.entities.projectiles[0].age, 1);
    assert_eq!(lp.common.lv.entities.projectiles[0].core.join, join);
    lp.common.lv.entities.projectiles.clear();
    lp.common.lv.entities.projectiles.restore(
        original,
        sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst,
    );
}

static LIFECYCLE_VALUE: AttachmentType<i32> = AttachmentType {
    namespace: "test",
    name: "lifecycle_owner",
    default: || 0,
    codec: None,
    copy_on_death: false,
    sync_codec: None,
};

/// Registration memory shared by slot-bearing adapters to the lifecycle walk.
#[derive(Default)]
pub struct SlotIdentities {
    values: Attachments,
    index: Arc<Mutex<AttachmentIndex<EntityRef>>>,
    registrations: HashMap<u32, AttachmentRegistration>,
}

impl SlotIdentities {
    pub fn observe<T: HasAttachmentLifetime>(
        &mut self,
        owners: &mut JoinList<T, false>,
        epoch: WorldEpoch,
        id: fn(&T) -> u32,
    ) {
        owners.for_each_mut(|owner| {
            let id = id(owner);
            self.observe_one(owner, epoch, id);
        });
    }

    pub fn observe_one<T: HasAttachmentLifetime>(
        &mut self,
        owner: &mut T,
        epoch: WorldEpoch,
        id: u32,
    ) {
        use std::collections::hash_map::Entry;
        match self.registrations.entry(id) {
            Entry::Occupied(original) => {
                let current = owner
                    .attachment_lifetime()
                    .registration()
                    .expect("known owner lost its registration");
                assert!(
                    original.get().same_registration(&current),
                    "owner {id} changed registration"
                );
            }
            Entry::Vacant(entry) => {
                LIFECYCLE_VALUE
                    .set(&mut self.values, Holder::Entity(id), id as i32)
                    .unwrap();
                owner.attachment_lifetime().bind(
                    &mut self.values,
                    &self.index,
                    EntityRef::new(epoch, id),
                );
                entry.insert(owner.attachment_lifetime().registration().unwrap());
            }
        }
    }
}
