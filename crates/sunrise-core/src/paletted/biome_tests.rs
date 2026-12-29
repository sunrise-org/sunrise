//! Biome and noise biome containers: widths, `with_bits` and `map_values`.
use super::*;

const BIOMES: Strategy = Strategy::biomes(16);
const NOISE_BIOMES: Strategy = Strategy::noise_biomes(16);

fn values_of(container: &PalettedContainer) -> Vec<u32> {
    let mut out = vec![0; container.strategy().entries()];
    container.unpack(&mut out);
    out
}
/// `distinct` values over `strategy`'s entries, the first ones in ascending order.
fn cycle(strategy: Strategy, distinct: usize) -> PalettedContainer {
    let values: Vec<u32> = (0..strategy.entries())
        .map(|i| (i % distinct) as u32 * 3)
        .collect();
    PalettedContainer::from_values(strategy, &values)
}

/// Wire width asked for, bits stored, and the 64-bit words holding the entries.
#[test]
fn every_wire_width_is_stored_as_vanilla_stores_it() {
    let biomes = [
        (0, 0, 0),
        (1, 1, 64),
        (2, 2, 128),
        (3, 3, 196),
        (4, 4, 256),
        (5, 5, 342),
        (6, 6, 410),
        (7, 7, 456),
        (8, 8, 512),
        (9, 16, 1024),
    ];
    let noise = [
        (0, 0, 0),
        (1, 1, 1),
        (2, 2, 2),
        (3, 3, 4),
        (4, 16, 16),
        (5, 16, 16),
        (6, 16, 16),
        (7, 16, 16),
        (8, 16, 16),
        (9, 16, 16),
    ];
    for (strategy, entries, last_list, rows) in
        [(BIOMES, 4096, 8, biomes), (NOISE_BIOMES, 64, 3, noise)]
    {
        assert_eq!(strategy.entries(), entries);
        for (width, bits, words) in rows {
            let what = format!("{strategy:?} at width {width}");
            assert_eq!(
                strategy.wire_has_palette(width),
                width <= last_list,
                "{what}"
            );
            let made = PalettedContainer::with_bits(strategy, 7, width);
            let (sent, palette, sent_words) = made.to_wire();
            assert_eq!((sent, sent_words.len()), (bits, words), "{what}");
            let read = PalettedContainer::from_wire(strategy, width, palette, sent_words.to_vec())
                .unwrap();
            assert!(read.same_storage(&made), "{what}");
            assert_eq!(values_of(&read), vec![7; entries], "{what}");
        }
    }
}

#[test]
fn with_bits_leaves_room_for_the_values_to_come() {
    let single = PalettedContainer::with_bits(BIOMES, 7, 0);
    assert!(single.same_storage(&PalettedContainer::new(BIOMES, 7)));
    assert_eq!(single.heap_bytes(), 0);

    let mut wide = PalettedContainer::with_bits(BIOMES, 7, 3);
    for value in 1..8 {
        assert_eq!(wide.set(value as usize, 100 + value), 7);
        assert_eq!(wide.bits(), 3);
    }
    assert_eq!(wide.palette().unwrap()[..3], [7, 101, 102]);
    wide.set(9, 200);
    assert_eq!(wide.bits(), 4);
    assert_eq!(wide.get(0), 7);
}

#[test]
fn mapping_one_value_allocates_nothing() {
    let mapped = PalettedContainer::new(BIOMES, 7).map_values(Strategy::biomes(6), |v| v + 1);
    assert_eq!(mapped.uniform(), Some(8));
    assert_eq!((mapped.bits(), mapped.heap_bytes()), (0, 0));
    assert_eq!(mapped.strategy(), Strategy::biomes(6));
}

#[test]
fn mapping_a_list_keeps_its_words_and_unused_entries() {
    let mut source = cycle(BIOMES, 5);
    source.set(0, 77);
    source.set(0, 0);
    let mut calls = 0;
    let mapped = source.map_values(Strategy::biomes(7), |v| {
        calls += 1;
        100 - v
    });
    assert_eq!(calls, 6);
    let (bits, palette, words) = mapped.to_wire();
    let (source_bits, _, source_words) = source.to_wire();
    assert_eq!((bits, words), (source_bits, source_words));
    assert_eq!(palette, [100, 97, 94, 91, 88, 23]);
    let expected: Vec<u32> = values_of(&source).iter().map(|v| 100 - v).collect();
    assert_eq!(values_of(&mapped), expected);
}

#[test]
fn mapping_the_global_palette_repacks_its_values() {
    for source in [cycle(BIOMES, 300), cycle(NOISE_BIOMES, 9)] {
        assert!(source.is_global());
        let narrow = Strategy {
            global_bits: 10,
            ..source.strategy()
        };
        let mapped = source.map_values(narrow, |v| 1000 - v);
        assert!(mapped.is_global());
        assert_eq!(mapped.bits(), 10);
        let expected: Vec<u32> = values_of(&source).iter().map(|v| 1000 - v).collect();
        assert_eq!(values_of(&mapped), expected);
    }
}

/// Values that become equal share one palette entry, so whole-section questions stay right.
#[test]
fn a_map_that_merges_values_lists_each_result_once() {
    for (strategy, distinct) in [(BIOMES, 6), (BIOMES, 20), (NOISE_BIOMES, 6)] {
        let source = cycle(strategy, distinct);
        let mapped = source.map_values(strategy, |v| v % 2 + 40);
        assert_eq!(mapped.palette(), Some(&[40, 41][..]));
        let expected: Vec<u32> = values_of(&source).iter().map(|v| v % 2 + 40).collect();
        assert_eq!(values_of(&mapped), expected);

        let one = source.map_values(strategy, |_| 9);
        assert!(one.is_uniform(9));
        assert_eq!((one.uniform(), one.heap_bytes()), (Some(9), 0));
    }
    let global = cycle(BIOMES, 300).map_values(BIOMES, |v| v % 2);
    assert!(
        values_of(&global)
            .iter()
            .enumerate()
            .all(|(i, &v)| v == (i % 300 % 2) as u32)
    );
}

/// `PalettedContainer.unpack` looks at no entry of a palette kept in memory.
#[test]
fn an_unchecked_container_reads_entries_without_a_value_as_missing() {
    let empty = PalettedContainer::from_packed_unchecked(BIOMES, Vec::new(), None, 7).unwrap();
    assert_eq!(values_of(&empty.0), [7; 4096]);
    assert_eq!(empty.1, Some(PaletteError::BadPalette { len: 0 }));

    for (strategy, len) in [(BIOMES, 3), (BIOMES, 200), (NOISE_BIOMES, 5)] {
        let palette: Vec<u32> = (100..100 + len).collect();
        let entries = strategy.entries();
        let index = |i: usize| i as u32 % (len + 1);
        let words = pack_words(ceil_log2(len as usize), entries, (0..entries).map(index));
        let read = |words: &[u64]| {
            PalettedContainer::from_packed_unchecked(strategy, palette.clone(), Some(words), 7)
        };
        let (container, error) = read(&words).unwrap();
        let expected: Vec<u32> = (0..entries)
            .map(|i| if index(i) == len { 7 } else { 100 + index(i) })
            .collect();
        assert_eq!(values_of(&container), expected);
        let palette = len as usize;
        assert_eq!(
            error,
            Some(PaletteError::BadIndex {
                index: len,
                palette
            })
        );
        assert!(read(&words[1..]).is_err(), "too short");
    }
    // Vanilla looks the entries up to move them to the global palette.
    let palette: Vec<u32> = (0..300).collect();
    let words = pack_words(9, 4096, std::iter::repeat_n(300, 4096));
    let read = PalettedContainer::from_packed_unchecked(BIOMES, palette, Some(&words), 7);
    assert!(read.is_err());
}

/// The marks take no room in a container without any.
#[test]
#[cfg(target_pointer_width = "64")]
fn marks_do_not_widen_a_container() {
    assert_eq!(std::mem::size_of::<PalettedContainer>(), 56);
    let mut healthy = cycle(BIOMES, 6);
    let bytes = healthy.heap_bytes();
    healthy.set(0, 3);
    assert_eq!(
        (healthy.has_missing(), healthy.heap_bytes()),
        (false, bytes)
    );
}

/// `PalettedContainer.pack` throws for an entry without a value, however the container was
/// grown, mapped or copied since, and not once each of them is set.
#[test]
fn a_container_packs_again_once_every_missing_entry_is_set() {
    for strategy in [BIOMES, NOISE_BIOMES] {
        for distinct in [1, 6, 300] {
            let healthy = cycle(strategy, distinct);
            let missing = [3, 5, 63];
            let error = |entry| Err(PaletteError::MissingValue { entry });
            let mut broken = healthy.clone().with_missing(|i| missing.contains(&i));
            assert_eq!(values_of(&broken), values_of(&healthy));
            assert_ne!(broken, healthy);
            assert_eq!((broken.uniform(), broken.pack()), (None, error(3)));
            for copy in [
                broken.clone(),
                broken.map_values(strategy, |v| v + 1),
                broken.map_values(strategy, |_| 9),
            ] {
                assert_eq!(copy.pack(), error(3), "{strategy:?} {distinct}");
                assert_eq!((copy.value(4).is_some(), copy.value(5)), (true, None));
            }
            // More biomes than any palette lists, on the entries that have one.
            let mut grown = broken.clone();
            for i in (0..strategy.entries()).filter(|i| !missing.contains(i)) {
                grown.set(i, 1000 + i as u32 % 300);
            }
            assert_eq!(grown.pack(), error(3));

            broken.set(3, broken.get(3));
            broken.set(5, 77);
            assert_eq!(broken.pack(), error(63));
            broken.set(63, 77);
            assert!(!broken.has_missing());
            let mut expected = values_of(&healthy);
            (expected[5], expected[63]) = (77, 77);
            assert_eq!(
                broken.pack(),
                PalettedContainer::from_values(strategy, &expected).pack()
            );
            broken.unset(5, 8);
            assert_eq!((broken.get(5), broken.pack()), (8, error(5)));
        }
    }
}
