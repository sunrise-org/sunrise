# Advisory: native targets changed by the 26.4 engine

Eighteen replacement slots change signature and eight are gone with Minecraft 26.4. The stable `mod_api` surface does not name them. A `[[native.mixin]]` on one has to be updated, and native mods rebuild for the new build as always. Paths are under `sunrise_gameplay::game::server_side` unless they start with a crate name.

## Removed

| Target | Use instead |
|---|---|
| `natural_spawning::GameLevel::noise_biome`, `GameLevel::zoomed_biome` | `natural_spawning::GameLevel::biome_at`, the biome stored for the block |
| `natural_spawning::ServerGame::zoomed_spawn_biome`, `zoomed_spawn_cell` | none: spawning reads the biome stored for the block, with no zoom |
| `sunrise_gameplay_common::game::native_rain_read::rain_at_with_fallback` | `rain_at`, without the plains fallback |
| `creatures_server::borrowed_tick::ServerGame::mob_can_freeze` | `sunrise_sim::mobs::ai::can_freeze` |
| `potions_server::mob_can_be_affected` | `sunrise_items::items::EntityTypeTags::can_be_affected` |
| `enchant_effects::ServerGame::disk_predicate` | `enchant_effects::ServerGame::disk_matches`, on a decoded `DiskPredicate` |

## Changed signatures

- No `BiomeZoom` argument, since a biome is stored per block: in `sunrise_gameplay_common::game`, `native_rain_read::rain_at`, `weather::precipitation_at`, `container_loot_level::WorldLootSources::new`, `creatures::biome_facts::biome_facts_in`, `creatures::CommonGame::biome_facts` and `creatures::breeding::CommonGame::bred_rabbit_variant`.
- Blast pushes are `AddEntityMotion { id, impulse }` in place of `[f64; 3]`, sent as their own packets before the explosion's: `explosion::ServerGame::explosion_hurt_players`, `wind::ServerGame::wind_knockback`, and `lan_explode`, `lan_wind_burst` and `send_explosion` of `lan_particles::ServerGame`.
- `lan_particles::explosion_packet` keeps its types and ignores `sound`: the blast's sound is sent apart from the packet.
- `zombie_villagers::carry_over`, `convert_to_villager` and `convert_to_zombie_villager` take `tags: Option<&EntityTypeTags>` last, for the effect immunities, which 26.4 reads from one entity type tag per effect (`#immune_to_poison`, `#immune_to_wither`, ...).
- Sounds a component may leave out are `Option<String>`: `native_living_refs::ServerGame::equippable_slot_sound` and `sunrise_gameplay_common::game::waxing_common::tool_ability_result`.
- `sunrise_client_gameplay::game::client_side::debug_lines_client::ClientGame::fluid_state` returns `(&'static str, Option<[(&'static str, String); 2]>)`: the `level` and `source` properties, `None` for the empty fluid.
