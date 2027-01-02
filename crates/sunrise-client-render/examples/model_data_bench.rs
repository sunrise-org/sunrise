//! Model data publishing and lookup costs, for the chunk-mesh model data review.
//! `cargo run --release -p sunrise-client-render --example model_data_bench`
//!
//! Prints, per operation: publishing a tag with the gate off (unused: no reader
//! registered, the server/unmodded case) against gate on (the deep copy), and
//! looking the last entry up in a dense sorted snapshot by linear scan (before)
//! against binary search (after, what `mod_tint::model_data` does now).
use std::{hint::black_box, sync::Arc, time::Instant};
use sunrise_core::nbt::{Compound, Tag};
use sunrise_level::block_entities::BlockEntities;

fn bench(name: &str, iters: u32, mut run: impl FnMut(u32)) {
    run(0);
    let start = Instant::now();
    for i in 0..iters {
        run(i);
    }
    let per = start.elapsed().as_nanos() as f64 / f64::from(iters);
    println!("{name}: {per:.1} ns/op ({iters} iters)");
}

fn main() {
    let tag = Compound::from([
        ("arms".into(), Tag::Int(3)),
        ("pose".into(), Tag::Int(1)),
        ("label".into(), Tag::String("bench".into())),
        ("Items".into(), Tag::List(vec![Tag::Int(1); 27])),
    ]);
    let mut entities = BlockEntities::default();
    bench("publish gate off (unused)", 200_000, |i| {
        entities.publish_model_data_tag((i as i32 % 64, 64, 0), black_box(&tag));
    });
    assert!(!entities.has_model_data());
    entities.set_publish_model_data(true);
    bench("publish gate on (deep copy)", 200_000, |i| {
        entities.publish_model_data_tag((i as i32 % 64, 64, 0), black_box(&tag));
    });
    assert!(entities.has_model_data());

    // A dense section: every position in a 16x16x16 section, sorted as collect_model_data
    // leaves the snapshot.
    let mut snapshot: Vec<([i32; 3], Arc<Compound>)> = Vec::new();
    for x in 0..16 {
        for y in 0..16 {
            for z in 0..16 {
                snapshot.push(([x, y, z], Arc::new(tag.clone())));
            }
        }
    }
    snapshot.sort_unstable_by_key(|(pos, _)| *pos);
    let last = [15, 15, 15];
    bench("dense lookup linear (before)", 20_000, |_| {
        black_box(snapshot.iter().find(|(at, _)| *at == black_box(last)));
    });
    bench("dense lookup binary (after)", 200_000, |_| {
        black_box(
            snapshot
                .binary_search_by(|(at, _)| at.cmp(&black_box(last)))
                .ok()
                .map(|i| &snapshot[i].1),
        );
    });
}
