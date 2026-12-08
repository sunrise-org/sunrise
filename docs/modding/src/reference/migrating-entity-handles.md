# Migrating to exact entity and player handles

This page lists every breaking change to the mod API that comes with exact entity and player handles, each with the
code that stops compiling and the code that replaces it. It is written so that a coding agent can work through it
top to bottom: apply the search patterns in [Find every use](#find-every-use), then fix each compile error by its
entry in [Compile errors and fixes](#compile-errors-and-fixes), then run the [self-check](#self-check).

Every native mod rebuilds against the new build: a native binary targets the exact game build, and the changed
types below change their layout. Content-only mods have nothing to change.

## What changed, in one paragraph

An `EntityRef` now names one incarnation of one network id, so a handle kept across a removal never silently
resolves to a different entity that later reuses the id. A `PlayerRef` now names one player record (one login),
not a body: it stays equal across respawns and goes stale when the player disconnects. The body of a player at a
given moment is a new handle, `PlayerBodyRef`, which you get from `PlayerRef::body`. `PlayerRef::entity` is gone.

## The breaking rows

| # | Symbol | Before | After |
|---|---|---|---|
| 1 | `EntityRef::id` | `-> u32` | `-> EntityId` |
| 2 | `LivingRef::id` | `-> u32` | `-> EntityId` |
| 3 | `LivingView::id` | `-> u32` | `-> EntityId` |
| 4 | `EntitySubjectView::id` | `-> u32` | `-> EntityId` |
| 5 | `EntityClientView::id` | `-> u32` | `-> EntityId` |
| 6 | `EntityRef` equality and hash | epoch and id | epoch, id and incarnation |
| 7 | `EntityRef` wire bytes | epoch, id (`u32`) | epoch, id (`u32`), incarnation (`u64`) |
| 8 | `PlayerRef::entity` | `fn entity(self) -> EntityRef` | removed; `PlayerRef::body(host) -> Option<PlayerBodyRef>` |
| 9 | `From<PlayerRef> for EntityRef` | present | removed |
| 10 | `PlayerRef` equality and hash | the entity handle and the UUID | the world epoch and the record |
| 11 | `PlayerRef` wire bytes | entity handle, UUID | epoch, record (`u64`), UUID |
| 12 | `CommandInvocation::with_player` | `PlayerRef` | `PlayerBodyRef` |
| 13 | `PickupError::InTransaction` | variant | removed; use `Unsettled` |
| 14 | `LevelWriteError::InTransaction` | variant | removed; use `Unsettled` |
| 15 | `PortalError::InTransaction` | variant | removed; use `Unsettled` |
| 16 | `StructureTemplateError::InTransaction` | variant | removed; use `Unsettled` |
| 17 | `EntityTags::iter_utf16` order | saved list order | the tag set's own traversal order |
| 18 | A retained `EntityRef` after a replacement | resolved to the new entity with the same id | stale |
| 19 | A retained `PlayerRef` after a disconnect | resolved to a later login with the same UUID | stale (`None` from reads) |

Rows 1 to 17 are compile or wire changes. Rows 18 and 19 compile unchanged and behave differently, so they are
listed in [Behaviour that compiles unchanged](#behaviour-that-compiles-unchanged).

Added and not breaking: `EntityId`, `Incarnation`, `PlayerRecord`, `ReplicaSerial` and `ZeroId` (all at the root of
`mod_api`), `PlayerBodyRef`, `EntityRef::wire_id` and `EntityRef::incarnation`, `wire_id` on the other four types of rows 2 to 5,
`PlayerRef::record` and `PlayerRef::epoch`, `CommandInvocation::player_body`, `EntityTags::contains_utf16`, and more of
vanilla's `Mth` functions in `mod_api::mth`.

## Find every use

Run these in the mod's crate. Each one finds code that needs a change, and a miss means a compile error later, not a
silent bug.

```sh
rg -n '\.entity\(\)' src                       # PlayerRef::entity (rows 8, 9); not every hit is a player
rg -n 'InTransaction' src                      # rows 13 to 16
rg -n '\.id\(\)' src                           # rows 1 to 5, where the number is used as a u32
rg -n 'iter_utf16' src                         # row 17
rg -n 'with_player\(' src                      # row 12
rg -n 'EntityRef::new|PlayerRef \{' src tests # hand-built handles in tests
```

`.entity()` is also the right call on a `LivingRef`, a `MobRef`, an item or orb handle and a `PlayerBodyRef`; only
the ones whose receiver is a `PlayerRef` change.

## Compile errors and fixes

### `no method named entity found for struct PlayerRef` (rows 8 and 9)

A player's entity now depends on the body they have at that moment, which can be absent (between death and
respawn) or replaced (a respawn). Ask for it once where you need it, and handle `None`.

Before:

```rust,ignore
let position = player.entity().position(host);
let living = host.living(player.entity());
```

After:

```rust,ignore
let position = player.body(host).and_then(|body| body.entity().position(host));
let living = player.body(host).and_then(|body| host.living(body.entity()));
```

`PlayerBodyRef::entity` returns an exact `EntityRef`, and `From<PlayerBodyRef> for EntityRef` and
`From<PlayerBodyRef> for PlayerRef` exist, so `let entity: EntityRef = body.into();` works.
`body(host)` is `None` for a stale handle (the player disconnected, or the handle belongs to an earlier world open)
and while the player has no body. Treat `None` as you treated a stale `EntityRef`: skip the work, do not guess.

Read the body once and use it for several calls in the same hook. Do not keep a `PlayerBodyRef` across ticks: a
respawn makes it stale. Keep the `PlayerRef` and ask for the body again.

Where a hook gives you a `PlayerRef` and you want something that takes an `EntityRef`, the same rewrite applies:

Before:

```rust,ignore
let source = LootDamageSource::new(&damage_type, Some(player.entity()), Some(player.entity()));
```

After:

```rust,ignore
let attacker = player.body(host).map(PlayerBodyRef::entity);
let source = LootDamageSource::new(&damage_type, attacker, attacker);
```

A command executor that needs the player's entity gets it from the invocation: `invocation.player_body()` returns the
`PlayerBodyRef` the command runs as, under the same rule as `invocation.player()`.

### `expected u32, found EntityId` and the reverse (rows 1 to 5)

The id is a nonzero token, so `Option<EntityId>` is as small as a `u32`. The number the network carries is still
there: `get()` gives the `u32` that `host.entity(id)` takes, and `wire_id()` gives the signed Java `int` that
packets carry.

Before:

```rust,ignore
let id: u32 = entity.id();
let found = host.entity(id);
let instance = i64::from(holder.id());
```

After:

```rust,ignore
let id: u32 = entity.id().get();
let found = host.entity(id);
let instance = i64::from(holder.id().get());
```

To go the other way, from a raw number to the token, use `EntityId::new(raw)` (a `u32`, `None` for zero) or
`EntityId::from_wire(java_int)` (an `i32`, `None` for zero, all 32 bits kept). `host.entity(id: u32)` keeps taking a
`u32` and returns the handle for the entity that holds that id now, so the clientbound frame in
[Audio streams](../how-to/client/audio-streams.md) still carries the plain number.

If you compared an id to a literal or used it as a map key, compare `entity.id().get()`, or key the map by `EntityId`,
which is `Copy`, `Eq`, `Ord` and `Hash`.

### `EntityRef::new` or `PlayerRef { .. }` in a test (rows 6 and 10)

A mod never builds these in production code; the game mints them. A test that needs a handle gets it from the fake
host instead of making one up:

Before:

```rust,ignore
let entity = EntityRef::new(WorldEpoch::new(1), 7);
let kind = host.player(1).unwrap().entity().kind(&host).unwrap();
```

After:

```rust,ignore
let entity = host.entity(7).unwrap();
let body = host.player(1).unwrap().body(&host).unwrap();
let kind = body.entity().kind(&host).unwrap();
```

Declare the entity in the fake level first (`host.level.entity(7, kind)`), as [Testing a mod](../concepts/testing.md)
describes. `FakeHost::player(uuid)` gives a `PlayerRef` whose record is distinct for each joined player.

### `with_player` takes the wrong type (row 12)

`CommandInvocation::with_player` takes the body the command executes as.

Before:

```rust,ignore
let invocation = invocation.with_player(player);
```

After:

```rust,ignore
let Some(body) = player.body(host) else { return };
let invocation = invocation.with_player(body);
```

`invocation.player()` still returns the `PlayerRef`; it is `None` as before when the invocation's entity is no longer
that player.

### `no variant named InTransaction` (rows 13 to 16)

The four errors that said "an open transaction forbids this" now say `Unsettled`, the variant the other
transaction-sensitive operations already used. `Unsettled` means an open transaction (or other unsettled state)
holds something the operation could touch, and nothing changed. The fix is the same as before: run the operation
after the transaction ends.

Before:

```rust,ignore
let placed = level.place_template(host, &source, at, pivot, rotation, mirror);
if let Err(StructureTemplateError::InTransaction) = placed {
    retry_after_the_transaction();
}
```

After:

```rust,ignore
let placed = level.place_template(host, &source, at, pivot, rotation, mirror);
if let Err(StructureTemplateError::Unsettled) = placed {
    retry_after_the_transaction();
}
```

The same rename applies to `PickupError`, `LevelWriteError` and `PortalError`. `LevelWriteError` already had an
`Unsettled` variant; its `InTransaction` is gone, and a match that listed both now lists one. These are
`#[non_exhaustive]` enums, so a `_` arm keeps compiling, but check that it does not swallow the case you meant to
retry. The wire tags of the later variants shift where a variant was removed, which matters only if you stored an
encoded error.

### `iter_utf16` yields tags in another order (row 17)

`EntityTags` over a live entity now borrows the entity's tag set, which iterates in the order vanilla's
`HashSet<String>` does, not in the order the tags were added or saved. Membership tests are unchanged and stay
exact: `tags.contains("mymod:marked")`, and the new `tags.contains_utf16(units)` for a tag you hold as UTF-16 units.
Equality of two views still ignores order.

Before, relying on the saved order:

```rust,ignore
let first = tags.iter_utf16().next();
```

After: do not rely on an order. If the mod needs the oldest tag, store its own list in an attachment, or sort the
collected tags itself:

```rust,ignore
let mut all: Vec<&[u16]> = tags.iter_utf16().collect();
all.sort();
```

`a.iter_utf16().eq(b.iter_utf16())` is still the ordered comparison, now over traversal order, which two views of the
same set share. See [Entity tags](../concepts/parts/entity-parts-and-mob-goals.md#entity-tags).

## Behaviour that compiles unchanged

### A retained `EntityRef` goes stale instead of resolving to a replacement (row 18)

Before, `EntityRef` held the network id, so after an entity was removed and another took the id, the old handle read
the new entity. Now the handle holds the incarnation too, and every read and write on the old one refuses as stale
(`None`, `Err(Stale)`, `EntityResidency::Gone`). If your mod kept handles across ticks, nothing changes while the entity
lives. If it kept a handle to something that was removed, it now sees the removal.

Handles go stale in these cases:

- the entity was removed or unloaded, even if its id is reused;
- a non-player entity changed dimension: it is rebuilt under a new id, so the handle from before the trip is stale. To
  follow one entity across dimensions, follow its UUID (`entity.uuid(host)`) and ask `host.entity(id)` for the new
  handle. A vehicle that a player rides keeps its id and its handle;
- the world was reopened: handles of an earlier open are stale as before.

### A retained `PlayerRef` names one login (rows 10, 11 and 19)

Equality and `Hash` now follow the world epoch and the record:

| Situation | Result |
|---|---|
| The same player before and after a respawn | equal handles; `body(host)` returns the new body |
| The player disconnects | the handle is stale: reads return `None`, `body(host)` returns `None` |
| The same account logs in again | a new handle, not equal to the old one |
| Two live records with one UUID (a fake player made with a real player's profile) | distinct handles |

So a `HashMap<PlayerRef, _>` keyed before a respawn still finds its entry after it, and one keyed before a
disconnect does not find the reconnected player. Key long-lived data by UUID (`player.uuid()`) when it must survive a
reconnect, and by `PlayerRef` when it must not.

`host.player(uuid)` and `host.players().server_players()` return the current handles.

### A vehicle carrying one player is saved with the player

A root vehicle carrying exactly one player is not written to its chunk once the player's file durably holds it. A mod
that read such a vehicle's NBT out of the chunk files on disk will not find it there. Read it from the running world
through its `EntityRef`.

### Logging out saves the player first

On logout the player's file is saved before the mount is removed, and the mount is released only after that save
has a durable outcome. If the save is rolled back, the mount is admitted again under the owner that is durably saved.

### The order of things you can observe

These follow vanilla now. They are not API changes, but a mod that relied on the earlier order may notice:

- entities tick in vanilla's tick-list order, fixed for the pass, not in per-kind batches;
- passengers are listed in `Entity.addPassenger` order;
- an entity's saved NBT writes its keys in `saveWithoutId` order;
- levels are visited Overworld first, then in key order;
- `LevelRef::visit_entities_in` keeps vanilla's untyped rule for dragon parts.

Mod hooks keep their names, sides and signatures; only the types listed above changed.

## Self-check

Work through this list before shipping the rebuilt mod:

1. `rg -n 'InTransaction' src` prints nothing.
2. `rg -n 'player\.entity\(\)|\.entity\(\)' src` prints only receivers that are not `PlayerRef` (a `LivingRef`, a
   `MobRef`, a `PlayerBodyRef`, an item or orb handle).
3. Every `body(host)` has a `None` path that skips the work, not an `unwrap` that panics in a hook.
4. No `PlayerBodyRef` is stored in a field, a static or an attachment. Store the `PlayerRef`, or the UUID.
5. No code keys a map by `EntityRef` expecting it to survive a dimension change. Key by UUID.
6. Every `entity.id()` that feeds a `u32` or an `i64` uses `.get()`, and a value that goes on the wire as a Java
   `int` uses `.wire_id()`.
7. No code reads the first tag from `iter_utf16` as the oldest.
8. `cargo sunrise-mod check` passes, then `cargo test`, then run the mod once on a world with a respawn, a death
   and a dimension change.
9. `cargo sunrise-mod pin` (the tool's own command) has re-pinned the mod to the build you rebuilt against.

For the rules a changed signature follows, see [The manifest and the package](manifest.md) and
[Wire types](../concepts/wire-types.md). For how the API reports a change between two builds, see
[the SDK's surface](sdk/02-surface.md).
