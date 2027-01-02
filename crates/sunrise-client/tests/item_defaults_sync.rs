//! Play-phase sync of a world's item default components over a real loopback connection.
extern crate sunrise_client_lib as sunrise_client;
#[path = "support/loopback.rs"]
mod loopback;

use loopback::{Host, Resources, connect_vanilla_to_config};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use sunrise_client::{
    data_map_net::LocalDataMaps,
    item_defaults_net,
    lan::data::SyncData,
    net::{Event, LocalInventory},
};
use sunrise_protocol::packets::{Empty, configuration as cfg, play};
use sunrise_world::item_defaults::DefaultOverrides;

const TIMEOUT: Duration = Duration::from_secs(30);

fn overrides() -> DefaultOverrides {
    BTreeMap::from([(
        "minecraft:iron_ingot".to_owned(),
        BTreeMap::from([("minecraft:max_stack_size".to_owned(), Some(json!(75)))]),
    )])
}

fn host() -> Host {
    let mut sync = SyncData::empty();
    sync.item_overrides = Arc::new(overrides());
    Host::start(
        sync,
        "Item default sync",
        LocalDataMaps::from_entries(vec![]),
    )
}

/// The overrides arrive before anything that can hold a stack.
#[test]
#[ignore = "daily"]
fn a_sunrise_client_gets_the_overrides_before_any_stack() {
    let (_resources, data) = Resources::new("item-defaults-sync", "sunrise");
    let mut host = host();
    let session = loopback::connect(host.port(), "Sunrise", &data, LocalInventory::default());
    let deadline = Instant::now() + TIMEOUT;
    let mut synced = None;
    loop {
        host.tick();
        for receipt in session.poll() {
            let (event, _credit) = receipt.into_parts();
            let event = match event {
                Event::Configuration(task) => match task.handle() {
                    Some(effect) => effect,
                    None => continue,
                },
                Event::Cookie(task) => {
                    task.handle();
                    continue;
                }
                Event::FinishConfiguration(change) => {
                    change.acknowledge();
                    continue;
                }
                event => event,
            };
            match event {
                Event::Disconnected { reason, .. } => panic!("disconnected: {reason}"),
                Event::Packet(packet) => match *packet {
                    play::Clientbound::CustomPayload(p)
                        if p.channel == item_defaults_net::CHANNEL =>
                    {
                        assert!(synced.is_none(), "one set at join");
                        synced = Some(item_defaults_net::decode(&p.data).unwrap());
                    }
                    play::Clientbound::UpdateRecipes(_)
                    | play::Clientbound::ContainerSetContent(_) => {
                        assert_eq!(synced, Some(overrides()));
                        return;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for the join");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "daily"]
fn a_vanilla_client_joins_without_the_overrides() {
    let mut host = host();
    let mut c = connect_vanilla_to_config(host.port(), "Vanilla");
    loop {
        let (id, payload) = c.recv().unwrap();
        match cfg::Clientbound::decode(id, &payload).unwrap() {
            cfg::Clientbound::SelectKnownPacks(_) => c
                .send(
                    &cfg::Serverbound::SelectKnownPacks(cfg::SelectKnownPacks { packs: vec![] })
                        .encode(),
                )
                .unwrap(),
            cfg::Clientbound::Disconnect(d) => panic!("disconnected: {:?}", d.reason),
            cfg::Clientbound::FinishConfiguration(_) => {
                c.send(&cfg::Serverbound::FinishConfiguration(Empty).encode())
                    .unwrap();
                break;
            }
            _ => {}
        }
    }
    c.reader
        .set_read_timeout(Some(Duration::from_millis(25)))
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        host.tick();
        match c.recv() {
            Ok((id, payload)) => match play::Clientbound::decode(id, &payload).unwrap() {
                play::Clientbound::CustomPayload(p) => {
                    assert_ne!(p.channel, item_defaults_net::CHANNEL);
                }
                play::Clientbound::Disconnect(d) => panic!("disconnected: {:?}", d.reason),
                play::Clientbound::Commands(_) => break,
                _ => {}
            },
            Err(error) if error.is_timed_out() => {
                assert!(Instant::now() < deadline, "timed out waiting for the join");
            }
            Err(error) => panic!("connection failed: {error}"),
        }
    }
}
