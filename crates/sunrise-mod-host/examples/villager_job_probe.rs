//! The game with a mod's villager job, `shop:clerk`, and its work site, a bookshelf: the Sunrise
//! side of tools/test_villager_mod_job_parity.py. Its package folder is written by that harness.
use mod_api::__private::native::BuiltMod;
use mod_api::{
    Hooks, Identifier, ModEntry, PoiKey, ProfessionDefinition, ProfessionKey,
    ProfessionWorkstation, RegisterVillagerProfessionsEvent, RegistrationContext, Side, Text,
    TradeSetKey,
};

struct Shop;
#[mod_api::__subscriptions]
impl Hooks for Shop {
    fn register_villager_professions(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterVillagerProfessionsEvent<'_>,
    ) {
        let id = |name| Identifier::parse(name).expect("a fixed name");
        let desk = PoiKey(id("shop:desk"));
        let mut name = Text::literal("Shop Clerk");
        name.style.color = Some("gold".into());
        event.professions.register(ProfessionDefinition {
            key: ProfessionKey(id("shop:clerk")),
            name: Some(name),
            workstations: vec![ProfessionWorkstation {
                poi: desk.clone(),
                block: id("minecraft:bookshelf"),
                properties: vec![],
                max_tickets: 2,
                valid_range: 2,
            }],
            held_poi: vec![desk.clone()],
            acquirable_poi: vec![desk],
            requested_items: vec![],
            secondary_blocks: vec![],
            work_sound: Some(id("minecraft:block.anvil.use")),
            trades: vec![(1, TradeSetKey(id("shop:clerk")))],
        });
    }
}

static BUILT: [BuiltMod; 1] = [BuiltMod {
    id: "shop",
    version: "0.1.0",
    side: Side::Server,
}];

fn main() {
    let startup = sunrise_client::entry::prepare();
    let mods = vec![ModEntry::new("shop", Box::new(Shop))];
    sunrise_mod_host::main_with(mods, &BUILT, &[], startup);
}
