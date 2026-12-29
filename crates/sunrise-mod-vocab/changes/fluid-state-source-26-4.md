# Water and lava are one fluid each, with `level` and `source` properties

Minecraft 26.4 registers `minecraft:water` and `minecraft:lava` alone. `minecraft:flowing_water` and `minecraft:flowing_lava` are gone, and a fluid state carries `level` and `source` instead of `falling`. The signatures and fields of the `mod_api` types are unchanged; their answers are not:

- `Registrar::fluid_key` for a `flowing_` vanilla id names no fluid, so the request fails as an unknown fluid. Hooks and reads that pass a fluid id give `minecraft:water` or `minecraft:lava` for flowing states too.
- `FluidState::matches` tests `level` and `source` on every state but the empty one. A `falling` constraint never matches, and a source now matches `level` = `8`, where it had no level before. The definitions of water and lava that `host.fluid_states()` reads and validates against carry the same two properties.
- `FluidState::falling` stays. It is true only for a state that is not a source and has amount 8.
- `CollisionQuery::can_stand_on_fluid` compares ids as they are, so `minecraft:flowing_lava` no longer counts as lava.
- `FluidKey::is_same` still equates a mod fluid's source and flowing entries, which stay two registry entries.

## Migration

- Replace the vanilla `flowing_` ids with `minecraft:water` or `minecraft:lava`, and test `FluidState::is_source` where the id told a source from a flowing state.
- Replace a constraint `falling` = `true` with `source` = `false` and `level` = `8`. To match any flowing state, constrain `source` = `false`.
