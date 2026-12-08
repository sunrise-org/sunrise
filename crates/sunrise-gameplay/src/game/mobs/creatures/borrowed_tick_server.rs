use super::*;
use smallvec::SmallVec;
use sunrise_gameplay_common::lan::mob_players::{GuestViews, acts_on_player};
use sunrise_sim::mobs::{
    LiveMobs, MobRows,
    ai::{Pause, TickProgress},
    player_selection::{PlayerSelection, TickPlayer},
};
use sunrise_sim::store::column::SlotColumn;
use sunrise_sim::store::entity_store::EntityStore;
use sunrise_sim::store::{base::EntityBase, key::EntityKey, occupant::ServerOccupant};

/// Route each player event to the player selected when it was emitted.
/// Untagged events retain the previous per-tick guest binding.
pub(in crate::game) fn route_player_events(
    events: &mut Vec<MobEvent>,
    from: usize,
    seen_guest: Option<u32>,
    guest_ids: &[(u32, u32)],
    guest_events: &mut Vec<(u32, u32, MobEvent)>,
    mob: u32,
) {
    let mut k = from;
    while k < events.len() {
        let (conn, tagged) = match &events[k] {
            MobEvent::ForPlayer { conn, .. } => (*conn, true),
            _ => (seen_guest, false),
        };
        if tagged {
            let MobEvent::ForPlayer { event, .. } = events.remove(k) else {
                unreachable!();
            };
            events.insert(k, *event);
        }
        // A hoglin broadcast carries the source's player, not the receiving
        // hoglin's independently selected player.
        if let MobEvent::HoglinAttackTarget {
            target: Who::Player,
            player,
            ..
        } = &mut events[k]
        {
            *player = conn;
        }
        // ShulkerBullet stores a target for later projectile ticks. Preserve
        // the selected guest's entity ID instead of the host-player sentinel.
        if let Some(conn) = conn
            && let MobEvent::Projectile { projectile: p, .. } = &mut events[k]
            && let ProjectileKind::ShulkerBullet { target, .. } = &mut p.kind
            && *target == Some(Who::Player)
        {
            *target = guest_ids
                .iter()
                .find(|g| g.0 == conn)
                .map(|g| Who::Mob(g.1));
        }
        if let Some(conn) = conn
            && acts_on_player(&events[k])
        {
            guest_events.push((conn, mob, events.remove(k)));
        } else {
            k += 1;
        }
    }
}

/// Where one of a stab's events is settled: by the game, or as the guest it acts on.
#[derive(Debug)]
enum StabDelivery {
    Host(MobEvent),
    Guest(u32, u32, MobEvent),
}

/// `KineticWeapon.damageEntities` finishes each contact's `LivingEntity.stabAttack` in turn and
/// broadcasts event 2 after them all: route each of the stab's events as
/// [`route_player_events`] does at the end of a tick, keeping their order across the host and
/// the guests.
fn route_stab_events(
    stabs: Vec<MobEvent>,
    seen_guest: Option<u32>,
    guest_ids: &[(u32, u32)],
    mob: u32,
) -> Vec<StabDelivery> {
    let mut deliveries = Vec::with_capacity(stabs.len());
    for event in stabs {
        let mut one = vec![event];
        let mut routed = Vec::new();
        route_player_events(&mut one, 0, seen_guest, guest_ids, &mut routed, mob);
        deliveries.extend(one.into_iter().map(StabDelivery::Host));
        deliveries.extend(
            routed
                .into_iter()
                .map(|(conn, mob, event)| StabDelivery::Guest(conn, mob, event)),
        );
    }
    deliveries
}

/// The pauses whose callbacks can change the players a tick saw (a hurt, an equipment event, a
/// stab that kills a guest): the tick's saved player selection is refreshed before it resumes.
fn refreshes_selection(pause: Option<&Pause>) -> bool {
    matches!(
        pause,
        Some(
            Pause::AfterDamage(_)
                | Pause::Equipment { .. }
                | Pause::RegisterBehaviors { .. }
                | Pause::Stab { .. }
        )
    )
}

fn guest_slot_index<T>(guests: &[(u32, T)]) -> sunrise_level::fast_hash::FxHashMap<u32, usize> {
    guests
        .iter()
        .enumerate()
        .map(|(slot, (conn, _))| (*conn, slot))
        .collect()
}

fn refresh_guest_slot_index<T>(
    slots: &mut sunrise_level::fast_hash::FxHashMap<u32, usize>,
    previous: &[(u32, T)],
    current: &[(u32, T)],
) {
    if !previous.iter().map(|g| g.0).eq(current.iter().map(|g| g.0)) {
        *slots = guest_slot_index(current);
    }
}

/// The live view of `player`, a saved selection's entry, by identity after a callback: the one
/// lent to the resumed tick for the guest it sees (`seen`), another guest's, or the host's
/// (`host`). A guest the callback killed or took out of play has none, and the selection drops it.
fn live_selection_view(
    player: &TickPlayer,
    seen: (Option<u32>, Option<&PlayerView>, Option<([i32; 4], u32)>),
    guests: &[(u32, PlayerView)],
    guest_slots: &sunrise_level::fast_hash::FxHashMap<u32, usize>,
    guest_identity: impl Fn(u32) -> Option<([i32; 4], u32)>,
    host: (Option<&PlayerView>, Option<([i32; 4], u32)>),
) -> Option<PlayerView> {
    let (seen_guest, active_player, active_identity) = seen;
    let (view, identity) = if player.connection == seen_guest {
        (active_player, active_identity)
    } else if let Some(conn) = player.connection {
        (
            guest_slots.get(&conn).map(|&slot| &guests[slot].1),
            guest_identity(conn),
        )
    } else {
        host
    };
    view.filter(|_| identity.is_some_and(|(_, id)| id == player.entity_id))
        .cloned()
}

type Working = SmallVec<[(EntityKey, EntityBase, bool); 4]>;

fn two_mut<T>(items: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    if i < j {
        let (low, high) = items.split_at_mut(j);
        (&mut low[i], &mut high[0])
    } else {
        let (low, high) = items.split_at_mut(i);
        (&mut high[0], &mut low[j])
    }
}

/// The mob rows seen read-only, each beside the working or stored base of its key.
struct RowsView<'v> {
    mobs: &'v SlotColumn<Mob>,
    store: Option<&'v EntityStore<ServerOccupant>>,
    working: &'v [(EntityKey, EntityBase, bool)],
}

impl<'v> RowsView<'v> {
    fn base(&self, key: EntityKey) -> Option<&'v EntityBase> {
        let working: &'v [(EntityKey, EntityBase, bool)] = self.working;
        working
            .iter()
            .find(|(held, ..)| *held == key)
            .map(|(_, base, _)| base)
            .or_else(|| self.store.and_then(|store| store.base(key)))
    }

    fn key_of(&self, id: u32) -> Option<EntityKey> {
        match self.store {
            Some(store) => {
                let key = store.by_id(mod_api::EntityId::new(id)?)?.entity_key()?;
                self.mobs.contains(key).then_some(key)
            }
            None => self
                .working
                .iter()
                .find(|(key, base, _)| base.id.get() == id && self.mobs.contains(*key))
                .map(|(key, ..)| *key),
        }
    }
}

impl LiveMobs for RowsView<'_> {
    fn find(&self, id: u32) -> Option<(&Mob, &EntityBase)> {
        let key = self.key_of(id)?;
        Some((self.mobs.get(key)?, self.base(key)?))
    }

    fn for_each(&self, visitor: &mut dyn FnMut(&Mob, &EntityBase)) {
        if self.store.is_some() {
            for (key, mob) in self.mobs.iter() {
                if let Some(base) = self.base(key) {
                    visitor(mob, base);
                }
            }
        } else {
            for (key, base, _) in self.working {
                if let Some(mob) = self.mobs.get(*key) {
                    visitor(mob, base);
                }
            }
        }
    }
}

/// The level's mob rows lent out of their column, with working copies of the bases a turn touches.
pub(in crate::game) struct LentMobs<'s> {
    mobs: SlotColumn<Mob>,
    store: Option<&'s EntityStore<ServerOccupant>>,
    working: Working,
}

impl<'s> LentMobs<'s> {
    fn over(mobs: SlotColumn<Mob>, store: &'s EntityStore<ServerOccupant>) -> Self {
        Self {
            mobs,
            store: Some(store),
            working: Working::new(),
        }
    }

    fn view(&self) -> RowsView<'_> {
        RowsView {
            mobs: &self.mobs,
            store: self.store,
            working: self.working.as_slice(),
        }
    }

    fn hold(&mut self, key: EntityKey) -> Option<usize> {
        if let Some(held) = self.working.iter().position(|(k, ..)| *k == key) {
            return Some(held);
        }
        let base = *self.store?.base(key)?;
        self.mobs.contains(key).then(|| {
            self.working.push((key, base, false));
            self.working.len() - 1
        })
    }

    fn hold_mut(&mut self, key: EntityKey) -> Option<usize> {
        let held = self.hold(key)?;
        self.working[held].2 = true;
        Some(held)
    }

    fn take_working(&mut self, key: EntityKey) -> EntityBase {
        let held = self
            .working
            .iter()
            .position(|(k, ..)| *k == key)
            .expect("row is held");
        self.working.swap_remove(held).1
    }

    fn into_parts(self) -> (SlotColumn<Mob>, Working) {
        (self.mobs, self.working)
    }
}

impl LentMobs<'static> {
    fn owned(mobs: SlotColumn<Mob>, store: &EntityStore<ServerOccupant>) -> Self {
        let working = mobs
            .iter()
            .map(|(key, _)| key)
            .filter_map(|key| store.base(key).map(|base| (key, *base, false)))
            .collect();
        Self {
            mobs,
            store: None,
            working,
        }
    }
}

impl MobRows for LentMobs<'_> {
    fn key_of(&self, id: u32) -> Option<EntityKey> {
        self.view().key_of(id)
    }

    fn row(&self, key: EntityKey) -> Option<(&Mob, &EntityBase)> {
        let view = self.view();
        Some((view.mobs.get(key)?, view.base(key)?))
    }

    fn row_mut(&mut self, key: EntityKey) -> Option<(&mut Mob, &mut EntityBase)> {
        let held = self.hold_mut(key)?;
        let mob = self.mobs.get_mut(key)?;
        Some((mob, &mut self.working[held].1))
    }

    fn pair_mut(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<((&mut Mob, &mut EntityBase), (&mut Mob, &mut EntityBase))> {
        if a == b {
            return None;
        }
        let held_a = self.hold_mut(a)?;
        let held_b = self.hold_mut(b)?;
        let (mob_a, mob_b) = self.mobs.get_pair_mut(a, b)?;
        let (base_a, base_b) = two_mut(self.working.as_mut_slice(), held_a, held_b);
        Some(((mob_a, &mut base_a.1), (mob_b, &mut base_b.1)))
    }

    fn for_each(&self, visitor: &mut dyn FnMut(&Mob, &EntityBase)) {
        LiveMobs::for_each(&self.view(), visitor);
    }

    fn with_rest<R>(
        &mut self,
        a: EntityKey,
        b: Option<EntityKey>,
        f: impl FnOnce(
            &mut Mob,
            &mut EntityBase,
            Option<(&mut Mob, &mut EntityBase)>,
            &dyn LiveMobs,
        ) -> R,
    ) -> Option<R> {
        if b == Some(a) {
            return None;
        }
        self.hold_mut(a)?;
        if let Some(b) = b {
            self.hold_mut(b)?;
        }
        let mut mob_a = self.mobs.remove(a)?;
        let mut mob_b = match b {
            Some(b) => match self.mobs.remove(b) {
                Some(mob) => Some((b, mob)),
                None => {
                    self.mobs.insert(a, mob_a);
                    return None;
                }
            },
            None => None,
        };
        let mut base_a = self.take_working(a);
        let mut base_b = b.map(|b| self.take_working(b));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let view = self.view();
            let other = match (mob_b.as_mut(), base_b.as_mut()) {
                (Some((_, mob)), Some(base)) => Some((mob, base)),
                _ => None,
            };
            f(&mut mob_a, &mut base_a, other, &view)
        }));
        self.mobs.insert(a, mob_a);
        self.working.push((a, base_a, true));
        if let (Some((b, mob)), Some(base)) = (mob_b, base_b) {
            self.mobs.insert(b, mob);
            self.working.push((b, base, true));
        }
        match outcome {
            Ok(result) => Some(result),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

/// One mob's turn carried across its stretches: what the tick resumes from and what its tail settles.
struct TurnState {
    id: u32,
    level_id: &'static str,
    capture: bool,
    events: Vec<MobEvent>,
    guest_events: Vec<(u32, u32, MobEvent)>,
    guests: GuestViews,
    guest_slots: sunrise_level::fast_hash::FxHashMap<u32, usize>,
    guest_ids: Vec<(u32, u32)>,
    spare: Option<PlayerView>,
    resume: Option<Pause>,
    movement: Option<sunrise_sim::mobs::ai::MobMovement>,
    air_answer: Option<sunrise_sim::breathing::Breath>,
    selection: Option<PlayerSelection>,
    resume_from: usize,
    resume_guest: Option<u32>,
    brain_from: usize,
    brain_pending: bool,
    paused_hurt: Option<Box<sunrise_sim::mobs::PausedMobHurt>>,
    moves: Vec<sunrise_sim::mobs::living::section_writes::PositionWrite>,
    restocks: Vec<sunrise_sim::mobs::villager_brain::RestockNotice>,
    pending_effects: Vec<MobEvent>,
    binding: Option<Option<u32>>,
    outcome: Option<Outcome>,
}

/// What a finished tick leaves for its tail, read while its rows were still lent.
struct Outcome {
    kept: bool,
    was_removed: bool,
    removal: Option<bool>,
    poof: Option<(u32, Vec3, f64, f64)>,
    lid_push: Option<MobEvent>,
    mounted: bool,
}

enum StretchRun {
    Paused(Pause),
    Settled(Option<sunrise_sim::mobs::PufferfishReaction>),
    Panicked(Box<dyn std::any::Any + Send>),
}

impl crate::game::ServerGame<'_> {
    /// The killing blow of a mob as the death hooks name it: its damage
    /// type and the causing entity's id (0 for none).
    pub(in crate::game) fn mob_damage_source(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
        m: &Mob,
    ) -> (&'static str, u32) {
        let (damage_type, attacker) = match m.last_damage {
            Some((d, _)) => (source_damage_type(d), d.attacker),
            None => ("minecraft:generic", None),
        };
        let attacker = match attacker {
            Some(Who::Mob(id)) => id,
            Some(Who::Player) => self
                .server
                .last_hurt_by_player
                .get(&id)
                .and_then(|credit| self.resolve_player_credit(lp, *credit))
                .and_then(|conn| self.player_entity_id_by_connection(lp, conn))
                .map_or(0, |id| id as u32),
            None => 0,
        };
        (damage_type, attacker)
    }

    /// Writes back the rows lent out of the level's mob column and the bases their turn changed.
    fn return_lent_mobs(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mobs: SlotColumn<Mob>,
        working: Working,
    ) {
        let mut spawned = std::mem::replace(&mut lp.common.lv.bodies.mobs, mobs);
        if !spawned.is_empty() {
            let keys: Vec<EntityKey> = spawned.iter().map(|(key, _)| key).collect();
            for key in keys {
                if let Some(mob) = spawned.remove(key) {
                    lp.common.lv.bodies.mobs.insert(key, mob);
                }
            }
        }
        for (key, base, written) in working {
            if written
                && lp
                    .common
                    .lv
                    .store
                    .base(key)
                    .is_some_and(|stored| *stored != base)
            {
                self.commit_base(lp, key, &base);
            }
        }
    }

    /// Runs `f` with the level's mob rows lent out of their column, then returns them.
    pub(in crate::game) fn with_lent_mobs<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        f: impl FnOnce(
            &mut Self,
            &mut crate::game::server_side::ServerTurn,
            &mut LentMobs<'static>,
        ) -> R,
    ) -> R {
        let column = std::mem::take(&mut lp.common.lv.bodies.mobs);
        let mut rows = LentMobs::owned(column, &lp.common.lv.store);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self, lp, &mut rows)));
        let (column, working) = rows.into_parts();
        self.return_lent_mobs(lp, column, working);
        match outcome {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    fn mob_ticks_on(&self, lp: &crate::game::server_side::ServerTurn, key: EntityKey) -> bool {
        let lv = &lp.common.lv;
        lv.store.base(key).is_some_and(|base| !base.is_removed())
            && lv.bodies.mobs.get(key).is_some_and(|m| !m.removed)
    }

    fn mob_has_tick_enchantments(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> bool {
        lp.common.lv.bodies.mobs.get(key).is_some_and(|m| {
            mod_api::EquipmentSlot::ALL.into_iter().any(|slot| {
                sunrise_sim::mobs::finalize::equipment_slot(m, slot).is_some_and(|stack| {
                    world_stations!(self)
                        .enchantments
                        .has_component(&stack.project(), "minecraft:tick")
                })
            })
        })
    }

    /// Rebuilds the others' view every mob of the tick reads: rows, index, grid, villager and solid slots.
    fn rebuild_seen_cache(&mut self, lp: &crate::game::server_side::ServerTurn) {
        let uuid = self.common.level.player_uuid;
        let mut seen_buf = std::mem::take(&mut self.common.creatures.seen_buf);
        let mut index = std::mem::take(&mut self.common.creatures.seen_index);
        let mut villagers = std::mem::take(&mut self.common.creatures.villager_slots_buf);
        let mut solids = std::mem::take(&mut self.common.creatures.solid_slots_buf);
        let mut grid = std::mem::take(&mut self.common.creatures.seen_grid);
        seen_buf.clear();
        index.clear();
        villagers.clear();
        solids.clear();
        {
            let lv = &lp.common.lv;
            let items = self.items();
            seen_buf.extend(lv.bodies.mobs.iter().filter_map(|(key, m)| {
                let base = lv.store.base(key)?;
                Some(m.seen(base, uuid, items))
            }));
        }
        for (slot, s) in seen_buf.iter().enumerate() {
            index.entry(s.id).or_insert(slot as u32);
            if s.may_block_mobs() {
                solids.push(slot as u32);
            }
            if s.species == Species::Villager {
                villagers.push(slot as u32);
            }
        }
        grid.rebuild(seen_buf.iter().map(|s| s.bounds));
        self.common.creatures.seen_buf = seen_buf;
        self.common.creatures.seen_index = index;
        self.common.creatures.villager_slots_buf = villagers;
        self.common.creatures.solid_slots_buf = solids;
        self.common.creatures.seen_grid = grid;
    }

    fn ensure_seen_cache(&mut self, lp: &crate::game::server_side::ServerTurn, id: u32) {
        let creatures = &self.common.creatures;
        if creatures.seen_buf.is_empty()
            || creatures.seen_buf.len() != lp.common.lv.bodies.mobs.len()
            || !creatures.seen_index.contains_key(&id)
        {
            self.rebuild_seen_cache(lp);
        }
    }

    /// Re-reads one mob's row of the others' view after its turn; a mob that left stays as a removed row.
    fn refresh_seen_slot(
        &mut self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        id: u32,
        kept: bool,
    ) {
        let Some(slot) = self
            .common
            .creatures
            .seen_index
            .get(&id)
            .map(|&s| s as usize)
        else {
            return;
        };
        let lv = &lp.common.lv;
        let current = lv
            .bodies
            .mobs
            .get(key)
            .zip(lv.store.base(key))
            .map(|(m, base)| m.seen(base, self.common.level.player_uuid, self.items()));
        let creatures = &mut self.common.creatures;
        let Some(row) = creatures.seen_buf.get_mut(slot) else {
            return;
        };
        match current {
            Some(mut seen) => {
                seen.alive &= kept;
                seen.removed |= !kept;
                creatures.seen_grid.update(slot, seen.bounds);
                *row = seen;
            }
            None => {
                row.alive = false;
                row.removed = true;
            }
        }
    }

    /// One mob's whole tick with its pauses: the lent stretches, the callbacks between them, then its tail.
    pub(in crate::game) fn mob_turn(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> Result<()> {
        let Some(id) = lp
            .common
            .lv
            .store
            .base(key)
            .filter(|b| !b.is_removed())
            .map(|b| b.id.get())
        else {
            return Ok(());
        };
        if !lp.common.lv.bodies.mobs.contains(key) {
            return Ok(());
        }
        let level_id = lp.common.lv.dim().id();
        let entries = self.common.is_logical_server();
        if entries && self.mob_has_tick_enchantments(lp, key) {
            self.tick_equipment_enchantments(lp, crate::game::commands::Target::Mob(id), id);
            if !self.mob_ticks_on(lp, key) {
                return Ok(());
            }
        }
        {
            let lv = &mut lp.common.lv;
            if let Some(m) = lv.bodies.mobs.get_mut(key) {
                super::super::inventory_tick::equipment_inventory_tick(
                    &lv.world,
                    self.common.res.facts(),
                    level_id,
                    &mut m.extra.equipment,
                );
            }
        }
        self.common.creatures.ticked.insert(id);
        self.ensure_seen_cache(lp, id);
        let capture = entries || self.entity_section_scope(lp).is_some();
        let guests = self.lan_guest_views(lp);
        let guest_ids = self.server.lan.as_ref().map_or_else(Vec::new, |host| {
            host.hub
                .guests
                .iter()
                .map(|g| (g.conn, g.entity_id as u32))
                .collect()
        });
        let mut st = TurnState {
            id,
            level_id,
            capture,
            events: std::mem::take(&mut self.common.creatures.event_buf),
            guest_events: Vec::new(),
            guest_slots: guest_slot_index(&guests),
            guest_ids,
            spare: guests.first().map(|g| g.1.clone()),
            guests,
            resume: None,
            movement: None,
            air_answer: None,
            selection: None,
            resume_from: 0,
            resume_guest: None,
            brain_from: 0,
            brain_pending: false,
            paused_hurt: None,
            moves: Vec::new(),
            restocks: Vec::new(),
            pending_effects: Vec::new(),
            binding: None,
            outcome: None,
        };
        sunrise_sim::mobs::living::section_writes::begin(capture);
        let driven = self.drive_mob_turn(lp, key, &mut st);
        sunrise_sim::mobs::living::section_writes::finish();
        if let Some(binding) = st.binding
            && let Some(host) = self.server.lan.as_mut()
        {
            match binding {
                Some(conn) => host.mob_players.insert(id, conn),
                None => host.mob_players.remove(&id),
            };
        }
        if st.events.is_empty() && st.guest_events.is_empty() {
            st.events.clear();
            self.common.creatures.event_buf = st.events;
        } else {
            self.common
                .creatures
                .pending
                .entry(level_id)
                .or_default()
                .batches
                .push_back(MobOutputBatch {
                    normal: NormalMobActions::new(std::mem::take(&mut st.events)),
                    guests: std::mem::take(&mut st.guest_events),
                });
        }
        if let Some(payload) = driven? {
            std::panic::resume_unwind(payload);
        }
        Ok(())
    }

    fn drive_mob_turn(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
    ) -> Result<Option<Box<dyn std::any::Any + Send>>> {
        loop {
            let run = self.mob_stretch(lp, key, st)?;
            #[cfg(any(test, feature = "test-support"))]
            if !matches!(run, StretchRun::Settled(None) | StretchRun::Panicked(_)) {
                BORROWED_MOB_YIELDS.with(|count| count.set(count.get() + 1));
            }
            let called = match run {
                StretchRun::Panicked(payload) => return Ok(Some(payload)),
                StretchRun::Settled(None) => break,
                StretchRun::Paused(paused) => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.mob_pause_callbacks(lp, key, st, paused)
                    }))
                }
                StretchRun::Settled(Some(sting)) => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.settle_sting(lp, st, sting)
                    }))
                }
            };
            if let Err(payload) = called {
                return Ok(Some(payload));
            }
            if !lp.common.lv.bodies.mobs.contains(key) {
                return Ok(None);
            }
            if st.resume.is_none() && !st.brain_pending {
                break;
            }
        }
        let tail = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.finish_mob_outcome(lp, key, st)
        }));
        Ok(tail.err())
    }

    /// One lent stretch of the mob's tick: the rows and the level's random go out, the tick runs to its end or pause, they come back.
    fn mob_stretch(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
    ) -> Result<StretchRun> {
        let id = st.id;
        let level_id = st.level_id;
        let mut lent = sunrise_sim::health::LentLevel::take(&mut lp.common.lv.world)
            .map_err(|r| format!("mob {id}: level random lent: {r:?}"))?;
        let column = std::mem::take(&mut lp.common.lv.bodies.mobs);
        let mut credit = std::mem::take(&mut self.server.last_hurt_by_player);
        let mut pushes = std::mem::take(
            &mut self
                .common
                .creatures
                .pending
                .entry(level_id)
                .or_default()
                .pushes,
        );
        let mut hit_sounds: Vec<super::NativeSound> = Vec::new();
        let mut paused_hurt = None;
        let mut leash_boats = std::mem::take(&mut self.server.leash_boats);
        leash_boats.clear();
        {
            let lv = &lp.common.lv;
            leash_boats.extend(lv.bodies.boats.iter().filter_map(|(boat, state)| {
                Some(super::super::boat_leads::boat_state(
                    lv.store.base(boat)?,
                    state,
                ))
            }));
        }
        self.server.leash_boats = leash_boats;
        sunrise_sim::mobs::living::section_writes::set_enabled(st.capture);
        let (parts, run) = {
            let mob_at = crate::game::server_side::ServerAtRef {
                g: &*self,
                lp: &*lp,
            };
            let creatures = &self.common.creatures;
            let mut w = mob_at.mob_world_base(&creatures.seen_buf);
            w.section_writer = None;
            w.asks_baby_spawn = true;
            w.others_grid = Some(&creatures.seen_grid);
            w.others_index = Some(&creatures.seen_index);
            w.others_villagers = Some(&creatures.villager_slots_buf);
            w.others_solid = Some(&creatures.solid_slots_buf);
            let mut level = sunrise_sim::health::DamageLevel::lent(
                &lp.common.lv.world,
                self.common.level_data.game_time,
                self.common.pack.assets.registry,
                &mut lent,
                Some(world_items!(self)),
                Some(&self.common.pack.block_registries),
                &self.common.damage_hooks,
            )
            .with_variants(world_variants!(self))
            .with_mob_hurt_handoff(&mut paused_hurt)
            .with_mob_uuids(&lp.common.lv.persist.uuids)
            .with_player_resolver(
                crate::game::server_side::entity_server::player_resolver!(lp; self),
                &mut credit,
            )
            .with_effects(crate::game::server_side::entity_server::hit_effects_of!(lp;
                self,
                None,
                in hit_sounds
            ))
            .with_reads(crate::game::server_side::entity_server::hit_reads_of!(lp; self));
            let mut rows = LentMobs::over(column, &lp.common.lv.store);
            let sampled = rows
                .row(key)
                .and_then(|(m, _)| super::super::tick_profile::start_mob(&m.kind));
            let run = self.tick_lent_mob(lp, key, st, &mut rows, &mut level, w, &mut pushes);
            super::super::tick_profile::end_mob(level_id, sampled);
            drop(level);
            (rows.into_parts(), run)
        };
        sunrise_sim::mobs::living::section_writes::set_enabled(false);
        let (column, working) = parts;
        self.return_lent_mobs(lp, column, working);
        let settled = lent
            .give_back(&mut lp.common.lv.world)
            .map_err(|r| format!("mob {id}: level random not settled: {:?}", r.reason));
        self.server.last_hurt_by_player = credit;
        self.common
            .creatures
            .pending
            .entry(level_id)
            .or_default()
            .pushes = pushes;
        self.server.pending_native_sounds.append(&mut hit_sounds);
        st.paused_hurt = paused_hurt;
        settled?;
        if !st.moves.is_empty() {
            for write in &st.moves {
                let _ = self
                    .edit_server(lp)
                    .set_position(ServerOccupant::Entity(key), write.to);
            }
            let _ = self.entity_sections_ticked_live(lp, &mut st.moves);
        }
        Ok(run)
    }

    /// The tick itself (or the brain events a sting left half applied) over the lent rows.
    #[allow(clippy::too_many_arguments)]
    fn tick_lent_mob(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
        rows: &mut LentMobs<'_>,
        level: &mut sunrise_sim::health::DamageLevel<'_>,
        w: MobWorld<'_>,
        pushes: &mut sunrise_sim::mobs::PendingPushes,
    ) -> StretchRun {
        let id = st.id;
        let teams = w.teams;
        if st.brain_pending {
            st.brain_pending = false;
            let sting = sunrise_sim::mobs::apply_brain_events_until_hurt(
                &mut *rows,
                &mut *level,
                &mut st.events,
                st.brain_from,
                teams,
                true,
            );
            return StretchRun::Settled(sting);
        }
        let resuming = st.resume.is_some();
        let from = if resuming {
            st.resume_from
        } else {
            st.events.len()
        };
        let mut w = w;
        let (mut host_player, host_identity) = (w.player.take(), w.player_identity);
        let seen_guest = if resuming {
            st.resume_guest
        } else if st.guests.is_empty() {
            None
        } else {
            let bound = self
                .server
                .lan
                .as_ref()
                .and_then(|host| host.mob_players.get(&id).copied());
            let conn = rows.row(key).and_then(|(m, base)| {
                super::super::lan_mobs::player_for(
                    m,
                    base.position(),
                    host_player.as_ref(),
                    &st.guests,
                    bound,
                )
            });
            st.binding = Some(conn);
            conn
        };
        let controlling_player_movement = rows
            .row(key)
            .and_then(|(m, _)| {
                sunrise_sim::mobs::equine::controlled(m).then(|| {
                    host_player
                        .as_ref()
                        .filter(|p| p.riding_vehicle == Some(id))
                        .map(|p| p.velocity)
                        .or_else(|| {
                            st.guests
                                .iter()
                                .find(|(_, p)| p.riding_vehicle == Some(id))
                                .map(|(_, p)| p.velocity)
                        })
                })
            })
            .flatten();
        let guest_slot = seen_guest.and_then(|conn| st.guest_slots.get(&conn).copied());
        let active_player = match (seen_guest, guest_slot) {
            (None, _) => host_player.take(),
            (Some(_), Some(k)) => st
                .spare
                .take()
                .map(|stand_in| std::mem::replace(&mut st.guests[k].1, stand_in)),
            (Some(_), None) => None,
        };
        let active_identity = match seen_guest {
            None => host_identity,
            Some(conn) => self.guest_identity(conn),
        };
        let selection = if resuming {
            let mut selection = st.selection.take();
            if refreshes_selection(st.resume.as_ref())
                && let Some(selection) = &mut selection
            {
                selection.refresh_views(|player| {
                    live_selection_view(
                        player,
                        (seen_guest, active_player.as_ref(), active_identity),
                        &st.guests,
                        &st.guest_slots,
                        |conn| self.guest_identity(conn),
                        (host_player.as_ref(), host_identity),
                    )
                });
            }
            selection
        } else if mod_api::__private::listened(mod_api::HookId::LivingChangeTarget)
            || rows.row(key).is_some_and(|(m, _)| {
                sunrise_sim::mobs::tame::reads_another_player(
                    m,
                    active_player.as_ref(),
                    seen_guest.and(host_player.as_ref()).into_iter().chain(
                        st.guests
                            .iter()
                            .enumerate()
                            .filter(|(k, _)| Some(*k) != guest_slot)
                            .map(|(_, (_, view))| view),
                    ),
                    |entity| {
                        host_identity.is_some_and(|(_, own)| own == entity)
                            || st.guests.iter().any(|(conn, _)| {
                                self.guest_identity(*conn)
                                    .is_some_and(|(_, guest)| guest == entity)
                            })
                    },
                )
            })
        {
            let mut players = Vec::new();
            if let (Some(view), Some((_, entity_id))) = (&active_player, active_identity) {
                players.push(TickPlayer {
                    entity_id,
                    connection: seen_guest,
                    view: view.clone(),
                });
            }
            if seen_guest.is_some()
                && let (Some(view), Some((_, entity_id))) = (&host_player, host_identity)
            {
                players.push(TickPlayer {
                    entity_id,
                    connection: None,
                    view: view.clone(),
                });
            }
            for (index, (conn, view)) in st.guests.iter().enumerate() {
                if Some(index) == guest_slot {
                    continue;
                }
                if let Some((_, entity_id)) = self.guest_identity(*conn) {
                    players.push(TickPlayer {
                        entity_id,
                        connection: Some(*conn),
                        view: view.clone(),
                    });
                }
            }
            PlayerSelection::new(players, active_identity.map(|(_, id)| id))
        } else {
            None
        };
        if let Some((_, base)) = rows.row(key) {
            let at = base.position();
            w.difficulty = self.common.local_difficulty(&lp.common, [at.x, at.y, at.z]);
        }
        w.player = active_player;
        w.player_identity = active_identity;
        w.player_selection = selection.as_ref();
        w.controlling_player_movement = controlling_player_movement;
        if !resuming {
            let writes = lp.common.lv.world.path_writes.as_deref().unwrap_or(&[]);
            let changes = sunrise_sim::mobs::collision_changes(&w, writes);
            if let Some((m, base)) = rows.row_mut(key) {
                sunrise_sim::mobs::apply_mob_pushes(m, base, pushes);
                sunrise_sim::mobs::blocks_changed(m, base, &changes);
            }
        }
        let was_removed = rows.row(key).is_some_and(|(m, _)| m.removed);
        let progress =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match st.resume.take() {
                Some(Pause::Breathing { air, known_speed }) => {
                    sunrise_sim::mobs::riders::resume_after_breathing(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        air,
                        known_speed,
                        st.air_answer.take(),
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                Some(Pause::Drink { resume, .. }) => sunrise_sim::mobs::riders::resume_after_drink(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    resume,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::Equipment { .. }) => sunrise_sim::mobs::riders::resume_after_equipment(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::RegisterBehaviors { stage }) => {
                    sunrise_sim::mobs::riders::resume_after_register_behaviors(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        stage,
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                Some(Pause::AfterDamage(damage)) => sunrise_sim::mobs::riders::resume_after_damage(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    damage,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::Breeding { resume, .. }) => {
                    sunrise_sim::mobs::riders::resume_after_birth(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        resume,
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                Some(Pause::Trample(_) | Pause::FallToPassengers(_)) => {
                    sunrise_sim::mobs::riders::resume_movement(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        &mut st.movement,
                        &mut st.events,
                    )
                }
                Some(Pause::InsideEffects(paused)) => {
                    sunrise_sim::mobs::riders::resume_after_inside_effects(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        paused,
                        &mut st.events,
                    )
                }
                Some(Pause::Stab { .. }) => sunrise_sim::mobs::riders::resume_after_stab(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::Consumption { .. }) => {
                    sunrise_sim::mobs::riders::resume_after_consumption(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                None => sunrise_sim::mobs::riders::tick_until_consumption(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    &mut st.events,
                    &mut st.movement,
                ),
            }));
        if rows
            .row(key)
            .is_some_and(|(m, _)| m.species() == Species::Villager)
        {
            for event in st.events.extract_if(from.., |event| {
                matches!(event, MobEvent::VillagerRestockStep(_))
            }) {
                let MobEvent::VillagerRestockStep(restock) = event else {
                    unreachable!()
                };
                st.restocks.push(restock);
            }
        }
        let returned = w.player.take();
        let switched = selection
            .as_ref()
            .filter(|selection| selection.has_switched())
            .and_then(|selection| selection.selected())
            .map(|player| player.connection);
        drop(w);
        if let (Some(_), Some(k)) = (seen_guest, guest_slot) {
            if matches!(progress, Ok(TickProgress::Paused(_))) {
                if let Some(player) = returned {
                    st.guests[k].1 = player;
                }
            } else {
                st.spare = returned.map(|v| std::mem::replace(&mut st.guests[k].1, v));
            }
        }
        let progress = match progress {
            Ok(progress) => progress,
            Err(payload) => {
                if let Some((m, _)) = rows.row_mut(key) {
                    m.despawn = mod_api::Despawn::default();
                }
                sunrise_sim::mobs::take_mob_pushes(&mut st.events, from, pushes);
                route_player_events(
                    &mut st.events,
                    from,
                    seen_guest,
                    &st.guest_ids,
                    &mut st.guest_events,
                    id,
                );
                return StretchRun::Panicked(payload);
            }
        };
        let kept = match progress {
            TickProgress::Complete(kept) => {
                st.movement = None;
                kept
            }
            TickProgress::Paused(paused) => {
                if matches!(paused, Pause::Breeding { .. }) {
                    sunrise_sim::mobs::apply_brain_events(
                        &mut *rows,
                        &mut *level,
                        &mut st.events,
                        from,
                        teams,
                    );
                }
                st.resume_from = from;
                st.resume_guest = seen_guest;
                st.selection = selection;
                sunrise_threads::work::clear_work();
                return StretchRun::Paused(paused);
            }
        };
        let mut lid_push = None;
        if rows
            .row(key)
            .is_some_and(|(m, _)| m.species() == Species::Shulker)
            && let Some(offset) = st.events[from..]
                .iter()
                .position(|event| matches!(event, MobEvent::LidPush { .. }))
        {
            lid_push = Some(st.events.remove(from + offset));
        }
        if st.capture
            && let Some((m, base)) = rows.row(key)
        {
            let captured = sunrise_sim::mobs::living::section_writes::drain_for(id, &mut st.moves);
            if kept && !m.removed && captured == 0 && m.previous != base.position() {
                st.moves.push(
                    sunrise_sim::mobs::living::section_writes::PositionWrite::captured(
                        id,
                        key,
                        m.previous,
                        base.position(),
                    ),
                );
            }
        }
        if let Some(connection) = switched {
            st.binding = Some(connection);
        }
        if let Some((m, _)) = rows.row_mut(key) {
            m.despawn = mod_api::Despawn::default();
        }
        sunrise_sim::mobs::take_mob_pushes(&mut st.events, from, pushes);
        let (removal, poof) = rows.row(key).map_or((None, None), |(m, base)| {
            if kept || m.removed || m.alive() {
                return (None, None);
            }
            let split = m.death_time >= 20
                && m.extra.size > 1
                && matches!(
                    m.species(),
                    Species::Slime | Species::MagmaCube | Species::SulfurCube
                );
            let poof = (m.death_time >= 20).then(|| {
                (
                    id,
                    base.position(),
                    f64::from(m.width()),
                    f64::from(m.height()),
                )
            });
            (
                (split || !m.extra.effects.is_empty()).then_some(split),
                poof,
            )
        });
        route_player_events(
            &mut st.events,
            from,
            seen_guest,
            &st.guest_ids,
            &mut st.guest_events,
            id,
        );
        st.brain_from = from;
        let sting = sunrise_sim::mobs::apply_brain_events_until_hurt(
            &mut *rows,
            &mut *level,
            &mut st.events,
            from,
            teams,
            true,
        );
        if sting.is_none()
            && st.events[from..]
                .iter()
                .any(|event| matches!(event, MobEvent::EffectMob { .. }))
        {
            let mut idx = from;
            while idx < st.events.len() {
                if matches!(st.events[idx], MobEvent::EffectMob { .. }) {
                    let event = st.events.remove(idx);
                    st.pending_effects.push(event);
                } else {
                    idx += 1;
                }
            }
        }
        st.outcome = Some(Outcome {
            kept,
            was_removed,
            removal,
            poof,
            lid_push,
            mounted: rows.row(key).is_some_and(|(m, _)| m.extra.mount.is_some()),
        });
        StretchRun::Settled(sting)
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

impl crate::game::ServerGame<'_> {
    fn flush_restocks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        st: &mut TurnState,
    ) {
        for restock in std::mem::take(&mut st.restocks) {
            self.villager_offers_open(lp, restock);
        }
    }

    fn settle_mob_pushes(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level_id: &'static str,
    ) {
        let mut pushes = std::mem::take(
            &mut self
                .common
                .creatures
                .pending
                .entry(level_id)
                .or_default()
                .pushes,
        );
        if !pushes.is_empty() {
            let keys: Vec<EntityKey> = lp
                .common
                .lv
                .bodies
                .mobs
                .iter()
                .map(|(key, _)| key)
                .collect();
            for key in keys {
                let Some(before) = lp.common.lv.store.base(key).copied() else {
                    continue;
                };
                let mut base = before;
                if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
                    sunrise_sim::mobs::apply_mob_pushes(m, &mut base, &mut pushes);
                }
                if base != before {
                    self.commit_base(lp, key, &base);
                }
            }
        }
        self.common
            .creatures
            .pending
            .entry(level_id)
            .or_default()
            .pushes = pushes;
    }

    fn refresh_turn_views(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
        whole: bool,
    ) {
        let guests = self.resume_guest_views(lp);
        refresh_guest_slot_index(&mut st.guest_slots, &st.guests, &guests);
        st.guests = guests;
        st.guest_ids.clear();
        if let Some(host) = self.server.lan.as_ref() {
            st.guest_ids
                .extend(host.hub.guests.iter().map(|g| (g.conn, g.entity_id as u32)));
        }
        st.spare = st.guests.first().map(|g| g.1.clone());
        if whole {
            self.rebuild_seen_cache(lp);
        } else {
            self.refresh_seen_slot(lp, key, st.id, true);
        }
    }

    /// Runs the owning-level step a pause asked for, with the rows and the level's random back in place.
    fn mob_pause_callbacks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
        mut paused: Pause,
    ) {
        let id = st.id;
        self.flush_restocks(lp, st);
        if !matches!(paused, Pause::Equipment { .. }) {
            self.settle_mob_pushes(lp, st.level_id);
        }
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(key)
            .is_some_and(|m| !m.removed)
        {
            match &mut paused {
                Pause::Consumption { decision, .. } => {
                    self.apply_fox_consumption(lp, decision);
                }
                Pause::Drink { stack, .. } => {
                    self.finish_mob_drink(lp, id, stack);
                }
                Pause::Breathing { air, .. } => {
                    st.air_answer = self.ask_mob_breath(lp, air);
                }
                Pause::Equipment { first, .. } => {
                    self.detect_mob_equipment_updates(lp, id, *first);
                }
                Pause::RegisterBehaviors { .. } => {
                    self.flush_resident_mob_parts(lp, id);
                }
                Pause::Breeding { event, .. } => {
                    if let Some(event) = event.take() {
                        self.deliver_breed(lp, *event, true);
                    }
                }
                Pause::AfterDamage(_) => {
                    if lp.common.lv.bodies.mobs.get(key).is_some_and(|m| {
                        m.has_protected_hurt() || sunrise_sim::mobs::creaking::has_pending_hurt(m)
                    }) {
                        let before_hurt = st.events.split_off(st.resume_from);
                        let _ = self.handle_mob_events(lp, before_hurt);
                    }
                    if lp
                        .common
                        .lv
                        .bodies
                        .mobs
                        .get(key)
                        .is_some_and(|m| !m.removed)
                    {
                        self.server.paused_mob_hurt.0 = st.paused_hurt.take();
                        self.finish_mob_damage_at(lp, key);
                        self.settle_creaking_hurt(lp, id);
                    }
                }
                Pause::Trample(trample) => {
                    self.trample_farmland(lp, id, false, *trample);
                }
                Pause::FallToPassengers(fall) => {
                    self.fall_to_passengers(lp, id, fall.distance, fall.modifier);
                }
                Pause::InsideEffects(inside) => {
                    let effects = std::mem::take(&mut inside.effects);
                    self.flush_mob_inside_live(lp, inside.mob, inside.join, effects);
                }
                Pause::Stab { events: raised } => {
                    let stabs = st.events.split_off(st.events.len() - *raised);
                    for delivery in route_stab_events(stabs, st.resume_guest, &st.guest_ids, id) {
                        match delivery {
                            StabDelivery::Host(event) => {
                                let _ = self.handle_mob_events(lp, vec![event]);
                            }
                            StabDelivery::Guest(conn, mob, event) => {
                                self.lan_guest_mob_events(lp, &mut vec![(conn, mob, event)]);
                            }
                        }
                    }
                }
            }
        }
        let whole = !matches!(paused, Pause::Breathing { .. });
        st.resume = Some(paused);
        self.refresh_turn_views(lp, key, st, whole);
    }

    /// `Pufferfish.touch` after its hurt: settle the hit, the poison and the sound, then let the brain events go on.
    fn settle_sting(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        st: &mut TurnState,
        mut sting: sunrise_sim::mobs::PufferfishReaction,
    ) {
        self.flush_restocks(lp, st);
        self.settle_mob_pushes(lp, st.level_id);
        let before_hurt = st.events.drain(st.brain_from..sting.at).collect();
        let _ = self.handle_mob_events(lp, before_hurt);
        let target = sting.target_key();
        let fish = sting.fish_key();
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(target)
            .is_some_and(|m| sting.same_target(target, m))
        {
            if let Some(hit) = st.paused_hurt.take() {
                self.server.paused_mob_hurt.0 = Some(hit);
                if let Some((hurt_key, hurt)) = self.complete_mob_hurt(lp, target, false) {
                    sting.resolved_hit(hurt);
                    self.finish_mob_damage_at(lp, hurt_key);
                } else {
                    sting.resolved_hit(false);
                }
            } else {
                self.finish_mob_damage_at(lp, target);
            }
            self.settle_creaking_hurt(lp, sting.target);
        }
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(fish)
            .is_some_and(|m| sting.same_fish(fish, m))
        {
            if let Some(ticks) = sting.poison_ticks()
                && lp
                    .common
                    .lv
                    .bodies
                    .mobs
                    .get(target)
                    .is_some_and(|m| sting.same_target(target, m))
            {
                let source = self.entity(lp, sting.fish);
                self.add_mob_effect(
                    lp,
                    sting.target,
                    sunrise_level::effects::EffectInstance::new("poison", ticks, 0),
                    source,
                );
            }
            let lv = &lp.common.lv;
            let sound = lv
                .bodies
                .mobs
                .get(fish)
                .zip(lv.store.base(fish))
                .and_then(|(mob, base)| sting.sound(fish, mob, base));
            if let Some(sound) = sound {
                let _ = self.handle_mob_events(lp, vec![sound]);
            }
            st.brain_pending = true;
        } else {
            st.events.truncate(st.brain_from);
        }
    }

    /// What follows a finished tick once its rows are home: the effects, the lid push, the death and the removal.
    fn finish_mob_outcome(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
    ) {
        let id = st.id;
        self.flush_restocks(lp, st);
        let Some(Outcome {
            kept,
            was_removed,
            removal,
            poof,
            lid_push,
            mounted,
        }) = st.outcome.take()
        else {
            return;
        };
        let effects = std::mem::take(&mut st.pending_effects);
        if !effects.is_empty() {
            let _ = self.handle_mob_events(lp, effects);
        }
        if let Some(MobEvent::LidPush {
            shulker,
            area,
            delta,
        }) = lid_push
        {
            self.server_shulker_lid_push(lp, shulker, area, delta);
        }
        let dead = {
            let lv = &lp.common.lv;
            lv.bodies
                .mobs
                .get(key)
                .zip(lv.store.base(key))
                .filter(|(m, _)| !m.alive() && !m.removed)
                .map(|(m, base)| (m.clone(), *base))
        }
        .filter(|_| self.server.died.insert(id));
        if let Some(poof) = poof {
            self.emit_death_poofs(lp, [poof]);
        }
        if !kept {
            let killed = lp
                .common
                .lv
                .bodies
                .mobs
                .get(key)
                .is_some_and(|m| !m.alive());
            if !was_removed && let Some(m) = lp.common.lv.bodies.mobs.get(key) {
                crate::game::record_departure!(
                    lp.common.lv.dim(),
                    id,
                    crate::game::native_hooks::mob_kind(m),
                    if killed {
                        Some("killed")
                    } else {
                        Some("discarded")
                    }
                );
            }
            self.server.died.remove(&id);
            self.server.last_hurt_by_player.remove(&id);
            if let Some(split) = removal {
                self.complete_mob_removal(lp, key, split);
            } else if mounted || self.has_seated_passengers(lp, id) {
                self.remove_mob_after(lp, id, false, |_, _| {});
            }
            let reason = if killed {
                sunrise_sim::store::base::RemovalReason::Killed
            } else {
                sunrise_sim::store::base::RemovalReason::Discarded
            };
            let _ = self.edit_server(lp).remove(key, reason);
        }
        if let Some((body, base)) = dead {
            self.mob_die(lp, &body, &base);
        }
        self.refresh_seen_slot(lp, key, id, kept);
    }

    fn mob_can_freeze(&self, m: &Mob) -> bool {
        if m.species() == Species::Skeleton {
            return false;
        }
        if m.species() == Species::SulfurCube && sunrise_sim::mobs::sulfur_cube::has_body(m) {
            return false;
        }
        if world_items!(self)
            .entity_type_tags
            .contains("minecraft:freeze_immune_entity_types", &m.kind.id)
        {
            return false;
        }
        let immune = world_items!(self)
            .item_tags
            .get("minecraft:freeze_immune_wearables");
        ![
            m.extra.body_id(),
            m.extra.head_id(),
            m.extra.slot_id(sunrise_items::equipment::CHEST),
            m.extra.slot_id(sunrise_items::equipment::LEGS),
            m.extra.slot_id(sunrise_items::equipment::FEET),
        ]
        .into_iter()
        .flatten()
        .any(|item| immune.is_some_and(|t| t.contains(item)))
    }

    pub(in crate::game) fn flush_mob_inside_live(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mob_id: u32,
        key: EntityKey,
        mut effects: mod_api::InsideEffects,
    ) {
        if effects.is_empty() || !lp.common.lv.bodies.mobs.contains(key) {
            return;
        }
        let mut access = GameMobInsideAccess {
            game: self,
            mob_id,
            key,
            lp: &mut *lp,
        };
        effects.apply_and_clear(&mut access);
    }
}

struct GameMobInsideAccess<'a, 'g> {
    game: &'a mut crate::game::ServerGame<'g>,
    mob_id: u32,
    key: EntityKey,
    pub lp: &'a mut crate::game::server_side::ServerTurn,
}

impl GameMobInsideAccess<'_, '_> {
    fn mob(&self) -> Option<&Mob> {
        self.lp
            .common
            .lv
            .bodies
            .mobs
            .get(self.key)
            .filter(|m| !m.removed)
    }

    fn base(&self) -> Option<&EntityBase> {
        self.mob()?;
        self.lp.common.lv.store.base(self.key)
    }

    fn mob_mut(&mut self) -> Option<&mut Mob> {
        self.lp
            .common
            .lv
            .bodies
            .mobs
            .get_mut(self.key)
            .filter(|m| !m.removed)
    }

    fn set_velocity(&mut self, velocity: Vec3) -> bool {
        if self.mob().is_none() {
            return false;
        }
        let mut edit = self.game.edit_server(self.lp);
        let Some((mut actor, _)) = edit.turn_view(self.key) else {
            return false;
        };
        actor.set_velocity(velocity);
        true
    }
}

impl mod_api::InsideEntityAccess for GameMobInsideAccess<'_, '_> {
    #[inline]
    fn id(&self) -> u32 {
        self.mob_id
    }

    #[inline]
    fn kind(&self) -> &str {
        self.mob().map_or("", |m| m.kind.id.as_str())
    }

    #[inline]
    fn is_alive(&self) -> bool {
        self.mob().is_some_and(Mob::alive)
    }

    #[inline]
    fn position(&self) -> [f64; 3] {
        self.base().map_or([0.0; 3], |b| {
            let at = b.position();
            [at.x, at.y, at.z]
        })
    }

    #[inline]
    fn bounding_box(&self) -> [[f64; 3]; 2] {
        self.mob()
            .zip(self.base())
            .map_or([[0.0; 3]; 2], |(m, base)| {
                let b = m.bounds(base);
                let (lo, hi) = (b.min_position(), b.max_position());
                [[lo.x, lo.y, lo.z], [hi.x, hi.y, hi.z]]
            })
    }

    #[inline]
    fn delta_movement(&self) -> [f64; 3] {
        self.base()
            .map_or([0.0; 3], |b| [b.velocity.x, b.velocity.y, b.velocity.z])
    }

    #[inline]
    fn fire_ticks(&self) -> i32 {
        self.mob().map_or(0, |m| m.fire_ticks)
    }

    #[inline]
    fn is_on_fire(&self) -> bool {
        self.mob().is_some_and(Mob::is_on_fire)
    }

    #[inline]
    fn fall_distance(&self) -> f64 {
        self.mob().map_or(0.0, |m| m.fall_distance)
    }

    #[inline]
    fn block_state(&self, pos: [i32; 3]) -> Option<mod_api::BlockState> {
        use sunrise_gameplay_common::game::api_values::TryIntoApi as _;
        let level = self.game.level(&*self.lp, self.lp.common.lv.dim().id())?;
        self.game
            .level_block_state(&*self.lp, level, pos)
            .and_then(|id| id.try_into_api().ok())
    }

    #[inline]
    fn push(&mut self, delta: [f64; 3]) -> bool {
        if !delta.iter().all(|v| v.is_finite()) {
            return false;
        }
        let Some(velocity) = self.base().map(|b| b.velocity) else {
            return false;
        };
        self.set_velocity(velocity.add_vector(Vec3::new(delta[0], delta[1], delta[2])))
    }

    #[inline]
    fn set_delta_movement(&mut self, velocity: [f64; 3]) -> bool {
        if !velocity.iter().all(|v| v.is_finite()) {
            return false;
        }
        self.set_velocity(Vec3::new(velocity[0], velocity[1], velocity[2]))
    }

    #[inline]
    fn make_stuck_in_block(&mut self, speed_multiplier: [f64; 3]) -> bool {
        if !speed_multiplier.iter().all(|v| v.is_finite()) {
            return false;
        }
        let Some(m) = self.mob_mut() else {
            return false;
        };
        m.fall_distance = 0.0;
        m.stuck_multiplier = Vec3::new(
            speed_multiplier[0],
            speed_multiplier[1],
            speed_multiplier[2],
        );
        true
    }

    #[inline]
    fn reset_fall_distance(&mut self) {
        if let Some(m) = self.mob_mut() {
            m.fall_distance = 0.0;
        }
    }

    #[inline]
    fn set_remaining_fire_ticks(&mut self, ticks: i32) {
        if let Some(m) = self.mob_mut() {
            m.fire_ticks = ticks;
        }
    }

    #[inline]
    fn add_effect(&mut self, effect: mod_api::EffectKey, duration: i32, amplifier: u8) -> bool {
        let Some(def) = mod_api::__private::effect_index(effect)
            .and_then(sunrise_game_data::potions::effect_by_index)
        else {
            return false;
        };
        let instance =
            sunrise_level::effects::EffectInstance::from_def(def, duration, i32::from(amplifier));
        self.game
            .add_mob_effect(self.lp, self.mob_id, instance, None)
    }

    #[inline]
    fn hurt_with_source(
        &mut self,
        damage_type: &str,
        amount: f32,
        direct: Option<mod_api::EntityRef>,
        causing: Option<mod_api::EntityRef>,
    ) -> bool {
        if self.mob().is_none() {
            return false;
        }
        let Some(at) = self.base().map(|b| b.position()) else {
            return false;
        };
        let subject_pos = [at.x, at.y, at.z];
        let Some((direct, causing, from)) = self.game.resolve_inside_damage_sources(
            self.lp,
            self.mob_id,
            crate::game::commands::Target::Mob(self.mob_id),
            subject_pos,
            direct,
            causing,
        ) else {
            return false;
        };
        self.game.hurt_target(
            self.lp,
            crate::game::commands::Target::Mob(self.mob_id),
            amount,
            damage_type,
            direct,
            causing,
            from,
        )
    }

    #[inline]
    fn set_block(&mut self, pos: [i32; 3], state: mod_api::BlockState) -> bool {
        use sunrise_gameplay_common::game::api_values::TryIntoEngine as _;
        let Some(level) = self.game.level(&*self.lp, self.lp.common.lv.dim().id()) else {
            return false;
        };
        let Ok(id) = state.try_into_engine(&*self.game) else {
            return false;
        };
        let flags = mod_api::BlockUpdateFlags::NEIGHBORS | mod_api::BlockUpdateFlags::CLIENTS;
        self.game
            .level_set_block(&mut *self.lp, level, pos, id, flags)
            .unwrap_or(false)
    }

    #[inline]
    fn destroy_block(&mut self, pos: [i32; 3], drop: bool) -> bool {
        let Some(level) = self.game.level(&*self.lp, self.lp.common.lv.dim().id()) else {
            return false;
        };
        self.game
            .level_destroy_block(self.lp, level, pos, drop, None, None, false)
            .is_some()
    }

    #[inline]
    fn apply_effect(&mut self, effect: mod_api::InsideEffect) {
        match effect {
            mod_api::InsideEffect::Freeze => {
                let can_freeze = self.mob().is_some_and(|m| self.game.mob_can_freeze(m));
                if let Some(m) = self.mob_mut() {
                    m.in_powder_snow = true;
                    if can_freeze {
                        m.ticks_frozen = (m.ticks_frozen + 1)
                            .min(sunrise_sim::motion::PlayerMotion::TICKS_REQUIRED_TO_FREEZE);
                    }
                }
            }
            mod_api::InsideEffect::ClearFreeze => {
                if let Some(m) = self.mob_mut() {
                    m.ticks_frozen = 0;
                }
            }
            mod_api::InsideEffect::FireIgnite => {
                if let Some(m) = self.mob_mut() {
                    m.fire_ignite_contact();
                }
            }
            mod_api::InsideEffect::LavaIgnite => {
                if let Some(m) = self.mob_mut()
                    && !m.fire_immune()
                {
                    m.ignite_for_ticks(300);
                }
            }
            mod_api::InsideEffect::Extinguish => {
                if let Some(m) = self.mob_mut() {
                    m.fire_ticks = m.fire_ticks.min(0);
                }
            }
        }
    }

    #[inline]
    fn apply_builtin(&mut self, action: mod_api::__private::BuiltinInsideAction) {
        match action {
            mod_api::__private::BuiltinInsideAction::PowderSnowMelt(pos) => {
                if self.mob().is_some_and(Mob::is_on_fire)
                    && self.game.can_entity_grief(&*self.lp, Some(self.mob_id))
                    && let Some(level) = self.game.level(&*self.lp, self.lp.common.lv.dim().id())
                {
                    let _ = self
                        .game
                        .level_destroy_block(self.lp, level, pos, false, None, None, false);
                }
            }
            mod_api::__private::BuiltinInsideAction::LayeredCauldronExtinguish { pos, state } => {
                if self.mob().is_some_and(Mob::is_on_fire) {
                    let [x, y, z] = pos;
                    self.game.cauldron_extinguish_at(
                        self.lp,
                        sunrise_core::position::BlockPos::new(x, y, z),
                        sunrise_world::registry::BlockStateId(state),
                    );
                }
            }
            mod_api::__private::BuiltinInsideAction::FireHurt(damage) => {
                self.hurt_with_source("minecraft:in_fire", damage, None, None);
            }
            mod_api::__private::BuiltinInsideAction::LavaHurt => {
                if self.mob().is_some_and(|m| !m.fire_immune())
                    && self.hurt_with_source("minecraft:lava", 4.0, None, None)
                    && let Some(at) = self.base().map(|b| b.position().components())
                    && let Some(m) = self.mob_mut().filter(|m| !m.silent)
                {
                    let pitch = 2.0 + m.random.next_float() * 0.4;
                    self.game
                        .server_play_sound("minecraft:entity.generic.burn", at, 0.4, pitch);
                }
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static BORROWED_MOB_YIELDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod guest_slot_tests {
    use super::{guest_slot_index, refresh_guest_slot_index};

    #[test]
    fn guest_slot_index_matches_rebuild_after_view_list_changes() {
        let initial = [(11, 1), (12, 2), (13, 3)];
        let mut previous = initial.as_slice();
        let mut slots = guest_slot_index(previous);
        for current in [
            &[(11, 4), (12, 5), (13, 6)][..],
            &[(13, 6), (11, 4), (12, 5)],
            &[(13, 6), (11, 4)],
            &[(13, 6), (11, 4), (14, 7)],
            &[(13, 6), (11, 4), (11, 5)],
            &[],
        ] {
            refresh_guest_slot_index(&mut slots, previous, current);
            assert_eq!(slots, guest_slot_index(current));
            previous = current;
        }
    }
}

#[cfg(test)]
#[path = "stab_pause_tests.rs"]
mod stab_pause_tests;
