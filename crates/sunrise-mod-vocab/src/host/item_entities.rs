//! Host method declarations; access defaults and game forwarders are generated.
#![allow(unused_variables)]
use crate::*;
/// The host's methods both sides share of the `item_entities` area, implemented by the game and reached through [`Host`].
#[sunrise_mod_api_macros::host_area]
pub trait ItemEntitiesHost {
    /// Side: both.
    /// Narrows an entity to a dropped item, or None for another kind, a
    /// stale handle, a client, or an item temporarily taken out for ticking.
    fn item_entity(&self, entity: EntityRef) -> Option<ItemEntityRef>;
}
/// The handles' reads of the `item_entities` area, implemented by the game and reached through [`Backend`].
// hidden: a handle's backend, reached through `Backend`; mods call the handle, never this trait
#[doc(hidden)]
#[sunrise_mod_api_macros::host_area]
pub trait ItemEntitiesBackend {
    /// Side: server.
    /// Lend `ItemEntity.getItem` once, as in [`ItemEntityRef::with_stack`].
    #[manual_handle]
    fn item_entity_stack(
        &self,
        item: ItemEntityRef,
        read: &mut dyn for<'a> FnMut(ItemStackView<'a>),
    ) -> Option<()>;
    /// Side: server.
    /// The signed pickup delay (`ItemEntity.pickupDelay`). `32767` is vanilla's
    /// infinite-delay sentinel (`set_never_pickup`). `None` when the handle is
    /// unavailable or outside a server.
    fn item_entity_pickup_delay(&self, item: ItemEntityRef) -> Option<i32>;
    /// Side: server.
    /// `ItemEntity.getAge`, including negative lifetime sentinels.
    fn item_entity_age(&self, item: ItemEntityRef) -> Option<i32>;
    /// Side: server.
    /// The UUID set by `ItemEntity.setTarget`, limiting pickup to that player;
    /// None also means an unavailable item. This is not the thrower.
    fn item_entity_target(&self, item: ItemEntityRef) -> Option<u128>;
    /// Side: server.
    /// `ItemEntity.getOwner`: the thrower as a resolved entity, not the pickup
    /// target. None for no thrower, an unloaded or different-level thrower,
    /// an unavailable handle, or one Sunrise cannot resolve.
    fn item_entity_owner(&self, item: ItemEntityRef) -> Option<EntityRef>;
}
/// The handles' writes of the `item_entities` area, implemented by the game and reached through [`BackendMut`].
// hidden: a handle's backend, reached through `Backend`; mods call the handle, never this trait
#[doc(hidden)]
#[sunrise_mod_api_macros::host_area]
pub trait ItemEntitiesBackendMut {
    /// Side: server.
    /// Writes a stack using `ItemEntity.setItem`. Passing `None` or an air stack
    /// stores an empty stack, which normal `ItemEntity.tick` discards on its next
    /// tick (use the removal handle to discard immediately). `Ok(false)` for an
    /// unavailable item or outside a server.
    ///
    /// The new stack is visible immediately. This write joins the item's level's
    /// innermost transaction, if any; abort restores the old stack for the same resident
    /// item. A block-entity tick does not open a transaction automatically;
    /// use the tick scope's `transaction` to commit this write and a subject
    /// edit together.
    fn item_entity_set_stack(
        &mut self,
        item: ItemEntityRef,
        stack: Option<ItemStack>,
    ) -> Result<bool, StackWriteError>;
    /// Side: server.
    /// `ItemEntity.setPickUpDelay`. An open transaction restores the previous delay on abort.
    fn item_entity_set_pickup_delay(&mut self, item: ItemEntityRef, ticks: i32) -> bool;
    /// Side: server.
    /// `ItemEntity.setDefaultPickUpDelay`: ten ticks.
    fn item_entity_set_default_pickup_delay(&mut self, item: ItemEntityRef) -> bool;
    /// Side: server.
    /// `ItemEntity.setNoPickUpDelay`.
    fn item_entity_set_no_pickup_delay(&mut self, item: ItemEntityRef) -> bool;
    /// Side: server.
    /// `ItemEntity.setNeverPickUp`: the infinite-delay sentinel 32767.
    fn item_entity_set_never_pickup(&mut self, item: ItemEntityRef) -> bool;
    /// Side: server.
    /// `ItemEntity.setTarget`; None allows any player to pick it up.
    /// An open transaction restores the previous target on abort.
    fn item_entity_set_target(&mut self, item: ItemEntityRef, target: Option<u128>) -> bool;
    /// Side: server.
    /// `ItemEntity.playerTouch(player)` now: the pickup the game's own pass runs when the item
    /// meets the player, with its pickup-delay and target checks, `item_picked_up` and
    /// `item_picked_up_post`, `Inventory.add` (what does not fit stays on the ground), the
    /// statistic (of the stack's count before `Inventory.add`, vanilla's
    /// `awardStat(ITEM_PICKED_UP, orgCount)`, also when only part of it fit) and the
    /// advancement criterion. `Ok` of the count `Inventory.add` took, whatever
    /// an `item_picked_up_post` listener then does with the rest: 0 when the delay, the target,
    /// a mod or a full inventory refused it, and for an item whose own pickup is running (a call
    /// from its `item_picked_up` or `item_picked_up_post` listener). One take goes to every client
    /// tracking the item, which plays the pickup animation and sound, wherever the player
    /// stands: of the stack's count before `Inventory.add` (vanilla's `orgCount`), also when
    /// only part of it fit, and none after an `item_picked_up_post` discard or when the ground
    /// keeps an `item_picked_up` replacement. It goes after `item_picked_up_post` and before the
    /// statistic and the criterion. `Err(Stale)` for a stale player or item handle, an item of
    /// another level than the one in place, or a dead player (the game's pickup skips the dead);
    /// `Err(OtherLevel)` for a player of another level; `Err(Unavailable)` on a client.
    ///
    /// Not transactional: the pickup commits at once, its take packet and sound included.
    /// Inside an open transaction it is refused with `Err(InTransaction)` and nothing is done.
    fn player_touch_item(
        &mut self,
        player: PlayerRef,
        item: ItemEntityRef,
    ) -> Result<u32, PickupError>;
    /// Side: server.
    /// `ExperienceOrb.playerTouch(player)` now, wherever the orb is in the level in place:
    /// refused while the player's `takeXpDelay` runs (`Ok(false)`); else `pickup_xp` fires first
    /// and a veto, a listener that removes the orb, or one that starts the player's delay (by
    /// taking another orb) refuses it (`Ok(false)`). While the orb's own pickup runs, for any
    /// player and from any of its callbacks (`pickup_xp`, `player_exp_cooldown_change`,
    /// `player_item_mend`, `player_xp_change`), a `touch_orb` of it is `Ok(false)` and fires
    /// nothing: one count gives its value once. Otherwise the delay is set to 2 and
    /// `player_exp_cooldown_change` hears it, one take goes to every client tracking the orb
    /// (which plays the pickup sound; no other sound is sent), none when that listener removed
    /// the orb (vanilla sends a take only for an entity not removed), the orb's value goes through
    /// Mending (its item chosen with the player's random) and the rest to the player's
    /// experience, and one of the orb's count is taken, a one-count orb discarded. `Ok(true)`
    /// once the delay is set, even when a Mending listener then removes the orb. The same for
    /// the host's own player and for a LAN guest.
    /// `Err` as for `player_touch_item`: `Err(Stale)` also for an orb of another level, and
    /// `Err(InTransaction)`, as the orb's take, Mending and the experience commit at once.
    fn player_touch_orb(
        &mut self,
        player: PlayerRef,
        orb: ExperienceOrbRef,
    ) -> Result<bool, PickupError>;
}
