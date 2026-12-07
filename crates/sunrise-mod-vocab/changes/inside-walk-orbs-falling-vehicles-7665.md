# Orbs, falling blocks, boats and minecarts take the shared inside walk

Experience orbs, falling blocks, boats and minecarts now run `Entity.checkInsideBlocks` through the shared walk players, mobs, items and projectiles take (`sunrise_sim::block_contact::sweep_movements`), and apply what it queued through `mod_api::InsideEffects::apply_and_clear`, as `InsideBlockEffectApplier.StepBasedCollector.applyAndClear` does (#7665). Each kind has its own `InsideEntityAccess` for the flush. What this changes for players:

- A burning orb, falling block, boat or minecart in a water cauldron is put out, and the cauldron drops one level (`LayeredCauldronBlock.handleEntityOnFireInside`).
- In a powder snow cauldron it is put out too, and the cauldron becomes a water cauldron one level lower.
- A mod's `entity_inside` part is now told about orbs, falling blocks, boats and minecarts, on each pass a boat or minecart makes. A part's `hurt_with_source` reaches them with its source entities: an orb loses health (`ExperienceOrb.hurtServer`), a falling block is only marked hurt and answers false (`FallingBlockEntity.hurtServer`), and a boat or minecart takes the hit through `vehicle_hurt_from`, as `/damage` would land it. A creative player behind the hurt gets past an `Invulnerable` save and breaks a vehicle at once (`instabuild`). This hurt does not go through `vehicle_contact_hurt`, which still takes a block part's `EntityWrite::Hurt` from `step_on`; use the `vehicle_damage` hook to observe both.
- A burning entity of the four kinds melts powder snow when `mob_griefing` allows it, as `EntityMobGriefingEvent` answers it for that entity, and the player's spawn protection no longer stops it (an entity that is no player always `mayInteract`).
- A falling block loaded with `Invulnerable:1b` now refuses a part's hurt: its flag is read from its own save, which Sunrise keeps apart from other entities' saves.
- An orb's move that was blocked outright is swept straight, as `Entity.move` records no move for it.
- An orb and a falling block now get the rest of `applyEffectsFromBlocks` too: rain puts them out, the extinguish sound plays when their fire goes out, and a fire that is out and was not lit this pass settles at 0. An orb draws the sound's pitch from its own random; Sunrise keeps none for a falling block, so its pitch comes from the server's effect random.

Not covered: Sunrise keeps no `ticksFrozen` for orbs and falling blocks, so powder snow's `FREEZE` counts nothing on them. Cobwebs and bubble columns still reach a falling block through its own walk, and `step_on` is unchanged for all four kinds.

The stable `mod_api` surface is unchanged. These native mixin targets and public Rust items change:

Removed. A `[[native.mixin]]` on one of them no longer resolves:
- `boat_lava_pass` on `ServerGame`. A boat's lava hurt is now one `lavaHurt` at a time: target `boat_lava_hurt(&mut self, join: JoinSeq) -> Option<LegacyRandom>`, which returns the boat's random when the hurt broke it.
- `vehicle_inside_steps` and `boat_pass_steps` on `ServerGame`, the separate vehicle walk from #7528. Boats and minecarts walk through `block_effects_walk` now, an internal helper that its `impl Fn` parameter keeps from being a target.
- `fire_damage_at` on `ServerGame`, which nothing called any more.
- `sunrise_sim::entities::OrbLavaEffects`, `lava_contacts_along` and `fluid_contacts_along`.

Changed signatures:
- `ExperienceOrb::finish_tick(&mut self, world: &World, (collision, facts, context, side), tick: OrbTickMove) -> bool`: it no longer takes `fluids`, `server` or the lava effects, and no longer applies lava. It runs the drag, the landing bounce and the age, and answers false for a burnt-out or 6000-tick-old orb. The sim's own `ExperienceOrb::tick_among` still runs `apply_lava_contact_damage` before it.
- `ExperienceOrb::apply_lava_contact_damage` plays the burn sound for each hurt: it knows no invulnerable or silent orb. A game server runs an orb's lava through the shared walk instead.
- `fire_batch_inside` takes `kind: &str` where it took `&'static str`.
- `vehicle_block_hurt` is now a private wrapper of `vehicle_hurt_from(target, (damage_type, amount, source), lava) -> (bool, bool)`, which also takes the hurt's source entities and returns whether the hit went through.

New targets on `ServerGame`: `orb_block_effects` (an orb's `applyEffectsFromBlocks` on the server), `boat_lava_hurt`, `vehicle_hurt_from`, `hurt_ticked_cart_from` (a hurt from a part's callback on a cart in the middle of its tick), `inside_melt_powder_snow`, `inside_hurt_source`, `inside_removed`, `refuses_damage_with` (the `Invulnerable` check `saved_refuses_damage` makes, for a flag the caller read), and the `inside_view_*` helpers the four accesses share. `apply_fire_effect` applies one `InsideBlockEffectType` to a fire and an optional frost. `Boat::box_with(answer, position)` is a boat's box at a position for a size answer.
