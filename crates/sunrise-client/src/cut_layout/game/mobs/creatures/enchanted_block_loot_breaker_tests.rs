use mod_api::{EnchantedBlockLootEvent, Hooks, LevelHost, ModEntry};
use mod_platform::testing::with_mods;
use std::sync::{Arc, Mutex};
use sunrise_core::geometry::Vec3;
use sunrise_core::identifier::Identifier;
use sunrise_gameplay::game::native_entity_refs::tests::with_game;
use sunrise_world::loot::bind::{GenerationSources, LootRegistry};
use sunrise_world::loot::kinds::RegistryKind;
use sunrise_world::loot::{LootData, PackOverlay};
use sunrise_world::rows::{RegistryRows, RowRegistry};
use {
    sunrise_gameplay_common::game::creatures::MobEvent,
    sunrise_gameplay_common::game::creatures::Projectile,
    sunrise_gameplay_common::game::creatures::ProjectileKind,
};

const POS: [i32; 3] = [1, 64, 1];

struct NoSources;
impl RegistryRows for NoSources {
    fn row(&self, _: RowRegistry, _: &Identifier) -> Option<u32> {
        None
    }
    fn has_tag(&self, _: RowRegistry, _: &Identifier, _: u32) -> bool {
        false
    }
}
impl GenerationSources for NoSources {
    fn rows(&self) -> &dyn RegistryRows {
        self
    }
    fn has_entry(&self, _: RegistryKind, _: &Identifier) -> bool {
        false
    }
    fn has_tag(&self, _: RegistryKind, _: &Identifier) -> bool {
        false
    }
    fn has_row_tag(&self, _: RowRegistry, _: &Identifier) -> bool {
        false
    }
    fn has_param_set(&self, _: &Identifier) -> bool {
        false
    }
    fn registered(&self) -> Option<&dyn LootRegistry> {
        None
    }
}

/// Records the entity of every read.
struct Heard(Arc<Mutex<Vec<Option<u32>>>>);
#[mod_api::__subscriptions]
impl Hooks for Heard {
    fn enchanted_block_loot(&self, _: &dyn LevelHost, event: &mut EnchantedBlockLootEvent<'_>) {
        self.0
            .lock()
            .unwrap()
            .push(event.entity.map(|e| e.id().get()));
    }
}

fn place(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
    block: &str,
) {
    let state = game.pack.assets.registry.default_state(block).unwrap();
    lp.common
        .lv
        .world
        .set(POS[0], POS[1], POS[2], state)
        .unwrap();
}
fn projectile(kind: ProjectileKind) -> Projectile {
    Projectile::new(kind, Vec3::ZERO, None)
}

/// `destroyBlock(pos, true, entity)` reaches the listener as `getEntity`:
/// the projectile on a chorus flower or a decorated pot, the villager or
/// ravager on a crop. A speleothem's `destroyBlock(pos, true)` names
/// nobody. Vanilla's tables for those three read no level, so a data pack
/// makes them read one.
#[test]
#[ignore = "daily"]
fn the_entity_destroy_block_names_reaches_the_listener() {
    let table = r#"{"pools":[{"rolls":1,"condition":{"type":"minecraft:table_bonus",
        "enchantment":"minecraft:fortune","chances":[1.0]},
        "entries":[{"type":"minecraft:item","name":"minecraft:stick"}]}]}"#;
    let files: Vec<(String, Vec<Vec<u8>>)> = [
        "chorus_flower",
        "decorated_pot",
        "pointed_dripstone",
        "wheat",
    ]
    .into_iter()
    .map(|block| {
        (
            format!("loot_table/minecraft:blocks/{block}"),
            vec![table.as_bytes().to_vec()],
        )
    })
    .collect();
    with_game(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)));
            let loot = LootData::load(
                &game.options.resources,
                &PackOverlay::new(&files),
                game.res.item_defaults(),
                |_| {},
                &NoSources,
            )
            .unwrap();
            let mut items = game.items().clone();
            items.set_loot_generation(loot.generation_arc());
            game.server_items = Some(Arc::new(items));
            game.server.server_loot.0.set(Some(Arc::new(loot)));
            let heard = Arc::new(Mutex::new(Vec::new()));
            let mods = vec![ModEntry::new("breaker", Box::new(Heard(heard.clone())))].into();
            with_mods(mods, || {
                let take = || std::mem::take(&mut *heard.lock().unwrap());

                place(game, lp, "minecraft:chorus_flower");
                game.projectile_breaks_block(lp, 77, &projectile(ProjectileKind::Snowball), POS);
                assert_eq!(take(), [Some(77)]);

                place(game, lp, "minecraft:decorated_pot");
                game.projectile_breaks_block(lp, 78, &projectile(ProjectileKind::Egg), POS);
                assert_eq!(take(), [Some(78)]);

                place(game, lp, "minecraft:pointed_dripstone");
                let mut arrow = projectile(ProjectileKind::Arrow {
                    base_damage: 2.0,
                    critical: false,
                    effect: None,
                });
                arrow.arrow.as_mut().unwrap().hit_speed = 1.0;
                game.projectile_breaks_block(lp, 79, &arrow, POS);
                assert_eq!(take(), [None]);

                place(game, lp, "minecraft:wheat");
                let harvest = MobEvent::BreakBlock {
                    pos: POS,
                    drop: true,
                    by: None,
                    breaker: Some(80),
                };
                game.handle_mob_events(lp, vec![harvest]).unwrap();
                assert_eq!(take(), [Some(80)]);
            });
        });
    });
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;
