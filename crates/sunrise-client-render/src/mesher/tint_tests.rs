//! The one-biome shortcut of `Tints::get` against the full blend. Needs the
//! prepared biome data, like the other mesher tests that load resources.
use super::*;

fn biomes() -> Biomes {
    let root = std::env::var_os("SUNRISE_MESH_TEST_RESOURCES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.local/sunrise-client")
                .join(sunrise_core::VANILLA_VERSION)
        });
    Biomes::load(&sunrise_assets::resource_source::ResourceRoot::directory(
        root.to_path_buf(),
    ))
    .unwrap()
}

/// A chunk whose every quart cell holds `biome`.
fn filled(cx: i32, cz: i32, biome: u16) -> Chunk {
    let mut chunk = Chunk::empty(cx, cz);
    for qy in 0..(384 / 4) {
        for qz in 0..4 {
            for qx in 0..4 {
                chunk.set_biome_cell(qx, qy, qz, biome);
            }
        }
    }
    chunk
}

#[test]
#[ignore = "daily"]
fn one_biome_shortcut_blends_like_the_full_square() {
    let biomes = biomes();
    let desert = biomes.id("minecraft:desert");
    let (cx, cz) = (3, -2);
    // Grass without and with the dark forest modifier, swamp noise, and
    // biomes whose foliage, dry foliage and water differ from the defaults.
    for name in [
        "minecraft:plains",
        "minecraft:dark_forest",
        "minecraft:swamp",
        "minecraft:mangrove_swamp",
        "minecraft:cherry_grove",
        "minecraft:warm_ocean",
        "minecraft:badlands",
    ] {
        let biome = biomes.id(name);
        let chunks: Vec<Vec<Chunk>> = (0..3)
            .map(|rz| {
                (0..3)
                    .map(|rx| filled(cx + rx - 1, cz + rz - 1, biome))
                    .collect()
            })
            .collect();
        // One desert column in the east neighbour, next to the section's edge,
        // where every blend radius reaches it.
        let mut east = filled(cx + 1, cz, biome);
        for qy in 0..(384 / 4) {
            east.set_biome_cell(0, qy, 2, desert);
        }
        let all = |rz: usize, rx: usize| Some(&chunks[rz][rx]);
        let uniform: [[Option<&Chunk>; 3]; 3] =
            std::array::from_fn(|rz| std::array::from_fn(|rx| all(rz, rx)));
        let mut mixed = uniform;
        mixed[1][2] = Some(&east);
        // A missing neighbour reads as plains.
        let mut missing = uniform;
        missing[0][0] = None;
        for (region, one_biome) in [
            (&uniform, true),
            (&mixed, false),
            (&missing, name == "minecraft:plains"),
        ] {
            for base_y in [MIN_Y, 0, 304] {
                for radius in [0, 1, 2, 5, 7] {
                    let new = || Tints::new(region, &biomes, radius, [cx, cz, base_y]);
                    let mut fast = new();
                    let mut full = new();
                    full.uniform = Some(None);
                    assert_eq!(
                        fast.uniform_biome().is_some(),
                        one_biome || radius == 0,
                        "{name} r{radius} y{base_y}"
                    );
                    for resolver in [
                        Resolver::Grass,
                        Resolver::Foliage,
                        Resolver::Dry,
                        Resolver::Water,
                    ] {
                        for y in 0..16 {
                            for z in 0..16 {
                                for x in 0..16 {
                                    assert_eq!(
                                        fast.get(resolver, x, y, z),
                                        full.get(resolver, x, y, z),
                                        "{name} resolver {resolver:?} r{radius} at {x} {y} {z} of y{base_y}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn biome_blend_wraps_signed_block_coordinates() {
    let biomes = Biomes::from_jsons(&[
        (
            "minecraft:plains",
            serde_json::json!({"effects": {"grass_color": 0x33_66_99}}),
        ),
        (
            "fixture:desert",
            serde_json::json!({"effects": {"grass_color": 0x97_61_33}}),
        ),
    ]);
    let desert = biomes.id("fixture:desert");
    let r = 3;
    for x in [i32::MIN + 1, i32::MAX] {
        let cx = x >> 4;
        let center = filled(cx, 0, desert);
        let mut region = [[None; 3]; 3];
        region[1][1] = Some(&center);
        let mut tints = Tints::new(&region, &biomes, r, [cx, 0, 64]);
        let mut sum = [0u32; 3];
        let mut distinct = [false; 2];
        for _ in -r..=r {
            for dx in -r..=r {
                let bx = x.wrapping_add(dx);
                let inside = bx >> 4 == cx;
                distinct[usize::from(inside)] = true;
                let c = if inside { 0x97_61_33 } else { 0x33_66_99 };
                for (total, shift) in sum.iter_mut().zip([16, 8, 0]) {
                    *total += c >> shift & 255;
                }
            }
        }
        assert_eq!(distinct, [true, true]);
        let n = ((2 * r + 1) * (2 * r + 1)) as u32;
        let expected = (sum[0] / n) << 16 | (sum[1] / n) << 8 | (sum[2] / n);
        assert_eq!(tints.get(Resolver::Grass, x & 15, 0, 8), expected);
    }
}

/// The mean of the colours of the biomes stored in the square around section-local `(x, z)`, read
/// block by block.
fn reference(
    region: &[[Option<&Chunk>; 3]; 3],
    biomes: &Biomes,
    resolver: Resolver,
    radius: i32,
    [x, y, z]: [i32; 3],
) -> u32 {
    let plains = biomes.id("minecraft:plains");
    let mut sum = [0; 3];
    for bz in z - radius..=z + radius {
        for bx in x - radius..=x + radius {
            let column = region[((bz + 16) / 16) as usize][((bx + 16) / 16) as usize];
            let biome = column.map_or(plains, |c| c.biome(bx, y, bz));
            let color = resolver.color(biomes, biome, bx, bz);
            for (total, shift) in sum.iter_mut().zip([16, 8, 0]) {
                *total += color >> shift & 255;
            }
        }
    }
    let n = ((2 * radius + 1) * (2 * radius + 1)) as u32;
    (sum[0] / n) << 16 | (sum[1] / n) << 8 | (sum[2] / n)
}

#[test]
fn a_tint_averages_the_biome_stored_for_every_block() {
    let biomes = Biomes::from_jsons(&[
        (
            "minecraft:plains",
            serde_json::json!({"effects": {"grass_color": 0x12_30_60, "foliage_color": 0x90_30_00, "water_color": 0x3F_76_E4}}),
        ),
        (
            "minecraft:desert",
            serde_json::json!({"effects": {"grass_color": 0xFA_60_0C, "foliage_color": 0x32_09_FF, "water_color": 0x32_A5_98}}),
        ),
    ]);
    let (plains, desert) = (biomes.id("minecraft:plains"), biomes.id("minecraft:desert"));
    let with = |cx, blocks: &[[i32; 3]]| {
        let mut chunk = filled(cx, 0, plains);
        for &[x, y, z] in blocks {
            chunk.set_biome(cx * 16 + x, y, z, desert);
        }
        chunk
    };
    let plain = with(0, &[]);
    // An oblique edge that never follows the quart cells.
    let slope: Vec<[i32; 3]> = (0..16)
        .flat_map(|z| (5 + z % 3..16).map(move |x| [x, 66, z]))
        .collect();
    let split = with(0, &slope);
    let one_block = with(0, &[[6, 66, 9]]);
    let east_edge = with(1, &[[0, 66, 5], [1, 66, 6]]);
    let east_inner = with(1, &[[4, 66, 5]]);
    let east_below = with(1, &[[0, 63, 5]]);
    let west_edge = with(-1, &[[15, 66, 2]]);
    let west_desert = filled(-1, 0, desert);
    // Each case's west, centre and east column, and the radii whose squares hold one biome.
    let cases: [(&str, [&Chunk; 3], &[i32]); 7] = [
        ("a slope", [&plain, &split, &plain], &[]),
        ("one block", [&plain, &one_block, &plain], &[]),
        ("the east edge", [&plain, &plain, &east_edge], &[0]),
        (
            "four blocks into the east",
            [&plain, &plain, &east_inner],
            &[0, 2],
        ),
        (
            "the section below",
            [&plain, &plain, &east_below],
            &[0, 2, 7],
        ),
        ("the west edge", [&west_edge, &plain, &plain], &[0]),
        ("a desert column", [&west_desert, &plain, &plain], &[0]),
    ];
    for (case, [west, centre, east], uniform) in cases {
        let region = [[None; 3], [Some(west), Some(centre), Some(east)], [None; 3]];
        for radius in [0, 2, 7] {
            let mut tints = Tints::new(&region, &biomes, radius, [0, 0, 64]);
            assert_eq!(
                tints.uniform_biome(),
                uniform.contains(&radius).then_some(plains),
                "{case}, radius {radius}"
            );
            for (resolver, query) in [
                (Resolver::Grass, mod_api::ColorResolver::Grass),
                (Resolver::Foliage, mod_api::ColorResolver::Foliage),
                (Resolver::Water, mod_api::ColorResolver::Water),
            ] {
                for y in [65, 66] {
                    for z in 0..16 {
                        for x in 0..16 {
                            let expected = reference(&region, &biomes, resolver, radius, [x, y, z]);
                            let at = format!("{case}, {resolver:?}, radius {radius}, {x} {y} {z}");
                            assert_eq!(tints.get(resolver, x, y - 64, z), expected, "{at}");
                            assert_eq!(
                                biome_tint([x, y, z], query, &region, &biomes, radius),
                                0xFF00_0000 | expected,
                                "{at}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_client_tint_query_blends_grass_and_foliage_across_a_biome_edge() {
    let biomes = Biomes::from_jsons(&[
        (
            "minecraft:plains",
            serde_json::json!({"effects": {"grass_color": 0x123060, "foliage_color": 0x903000}}),
        ),
        (
            "minecraft:desert",
            serde_json::json!({"effects": {"grass_color": 0x4A600C, "foliage_color": 0x3209FF}}),
        ),
    ]);
    let west = filled(0, 0, biomes.id("minecraft:plains"));
    let east = filled(1, 0, biomes.id("minecraft:desert"));
    let region = [[None; 3], [None, Some(&west), Some(&east)], [None; 3]];
    let mut mesher_tints = Tints::new(&region, &biomes, 1, [0, 0, 64]);

    // [15, 64, 8] averages six west and three east blocks, each channel's division truncating.
    for (resolver, expected) in [
        (mod_api::ColorResolver::Grass, 0xFF24_4044),
        (mod_api::ColorResolver::Foliage, 0xFF70_2355),
    ] {
        assert_eq!(
            biome_tint([15, 64, 8], resolver, &region, &biomes, 1),
            expected
        );
        assert_eq!(
            0xFF00_0000 | mesher_tints.get(Resolver::from(resolver), 15, 0, 8),
            expected
        );
    }
}

/// A pack root holding `files` (path, bytes), for colormap tests.
fn pack(files: &[(&str, Vec<u8>)]) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "sunrise-mesher-colormap-{}-{n}",
        std::process::id()
    ));
    for (path, bytes) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    root
}

/// A one-row PNG of RGBA pixels.
fn png_row(pixels: &[[u8; 4]]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, pixels.len() as u32, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels.concat()).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn a_polytone_colormap_tints_by_biome_and_keeps_the_biome_colour_where_transparent() {
    let biomes = Biomes::from_jsons(&[
        (
            "minecraft:plains",
            serde_json::json!({"effects": {"water_color": 0x3F76E4}}),
        ),
        (
            "minecraft:desert",
            serde_json::json!({"effects": {"water_color": 0x32A598}}),
        ),
    ]);
    // Left to right: transparent, red. Desert maps to column 1, plains (unnamed) to column 0.
    let root = pack(&[
        (
            "assets/mypack/polytone/colormaps/water.png",
            png_row(&[[0, 0, 0, 0], [255, 0, 0, 255]]),
        ),
        (
            "assets/mypack/polytone/colormaps/water.json",
            br#"{"x_axis": "biome_id", "y_axis": 0, "biome_id_mapper": {"minecraft:desert": 1, "texture_size": 2}}"#
                .to_vec(),
        ),
    ]);
    let colormaps = vec![Arc::new(
        crate::environment::Colormap::load(
            &sunrise_assets::resource_source::ResourceSource::directory(root.clone()),
            "mypack:water",
        )
        .unwrap(),
    )];
    for (biome, expected) in [(1, 0xFF_0000), (0, 0x3F_76E4)] {
        let chunks: Vec<Vec<Chunk>> = (0..3)
            .map(|rz| (0..3).map(|rx| filled(rx - 1, rz - 1, biome)).collect())
            .collect();
        let region: [[Option<&Chunk>; 3]; 3] =
            std::array::from_fn(|rz| std::array::from_fn(|rx| Some(&chunks[rz][rx])));
        let mut tints = Tints::new(&region, &biomes, 0, [0, 0, 64]);
        tints.colormaps = &colormaps;
        tints.water_colormap = Some(0);
        assert_eq!(tints.water(3, 4, 5), expected, "biome {biome}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_biome_colormap_blends_over_a_biome_edge_as_the_vanilla_water_tint_does() {
    let (plains_water, desert_water) = (0x3F_76E4, 0x32_A598);
    let biomes = Biomes::from_jsons(&[
        (
            "minecraft:plains",
            serde_json::json!({"effects": {"water_color": plains_water}}),
        ),
        (
            "minecraft:desert",
            serde_json::json!({"effects": {"water_color": desert_water}}),
        ),
    ]);
    let rgba = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255];
    // Each biome's column holds its own water colour, so the blended map must give vanilla's
    // blended water tint (ClientLevel.calculateBlockTint) everywhere.
    let colormap = |blend: &str| {
        let json = format!(
            r#"{{"x_axis": "biome_id", "y_axis": 0, {blend}
                "biome_id_mapper": {{"minecraft:desert": 1, "texture_size": 2}}}}"#
        );
        let root = pack(&[
            (
                "assets/mypack/polytone/colormaps/water.png",
                png_row(&[rgba(plains_water), rgba(desert_water)]),
            ),
            (
                "assets/mypack/polytone/colormaps/water.json",
                json.into_bytes(),
            ),
        ]);
        let map = crate::environment::Colormap::load(
            &crate::resource_source::ResourceSource::directory(root.clone()),
            "mypack:water",
        )
        .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        vec![Arc::new(map)]
    };
    let (desert, plains) = (biomes.id("minecraft:desert"), biomes.id("minecraft:plains"));
    // The west neighbours are desert, the section and the rest plains: an edge at x = 0.
    let chunks: Vec<Vec<Chunk>> = (0..3)
        .map(|rz| {
            (0..3)
                .map(|rx| filled(rx - 1, rz - 1, if rx == 0 { desert } else { plains }))
                .collect()
        })
        .collect();
    let region: [[Option<&Chunk>; 3]; 3] =
        std::array::from_fn(|rz| std::array::from_fn(|rx| Some(&chunks[rz][rx])));
    let blended = colormap("");
    let unblended = colormap(r#""biome_blend": false,"#);
    let mut edge_differs = false;
    for radius in [1, 3] {
        let tints = || {
            let mut t = Tints::new(&region, &biomes, radius, [0, 0, 64]);
            t.water_colormap = Some(0);
            t
        };
        let (mut map, mut plain, mut vanilla) = (tints(), tints(), tints());
        map.colormaps = &blended;
        plain.colormaps = &unblended;
        vanilla.water_colormap = None;
        for z in 0..16 {
            for x in 0..16 {
                let expected = vanilla.water(x, 4, z);
                assert_eq!(map.water(x, 4, z), expected, "r{radius} at {x} {z}");
                edge_differs |= plain.water(x, 4, z) != expected;
            }
        }
    }
    assert!(edge_differs, "the square must cross the edge somewhere");
}

#[test]
fn biome_colors_and_a_grass_block_colormap_replace_their_whole_biome_function() {
    let biomes = Biomes::from_jsons(&[(
        "minecraft:plains",
        serde_json::json!({"effects": {"water_color": 0x3F76E4}}),
    )]);
    // biome_colors gives water a flat green; a block modifier colours oak leaves with a map,
    // which Polytone spreads to the whole foliage function.
    let root = pack(&[
        (
            "assets/mypack/polytone/colors.json",
            br#"{"biome_colors": {"water": "0x00ff00"}}"#.to_vec(),
        ),
        (
            "assets/mypack/polytone/colormaps/leaves.png",
            png_row(&[[0, 0, 255, 255]]),
        ),
        (
            "assets/mypack/polytone/block_modifiers/oak.json",
            br#"{"targets": ["minecraft:oak_leaves"], "colormap": "mypack:leaves"}"#.to_vec(),
        ),
    ]);
    let modifiers = crate::environment::polytone_colormap_modifiers(
        &sunrise_assets::resource_source::ResourceSource::directory(root.clone()),
    );
    let functions = biome_functions(
        &sunrise_assets::resource_source::ResourceSource::directory(root.clone()),
        &modifiers,
    );
    let tints: Vec<_> = functions.iter().map(|(t, _)| *t).collect();
    assert_eq!(tints.len(), 2);
    assert!(tints[0] == [Tint::Foliage] && tints[1] == [Tint::Water]);
    let colormaps: Vec<_> = functions.into_iter().map(|(_, c)| Arc::new(c)).collect();
    let chunks: Vec<Vec<Chunk>> = (0..3)
        .map(|rz| (0..3).map(|rx| filled(rx - 1, rz - 1, 0)).collect())
        .collect();
    let region: [[Option<&Chunk>; 3]; 3] =
        std::array::from_fn(|rz| std::array::from_fn(|rx| Some(&chunks[rz][rx])));
    let mut tints = Tints::new(&region, &biomes, 0, [0, 0, 64]);
    tints.colormaps = &colormaps;
    tints.water_colormap = Some(1);
    assert_eq!(tints.water(3, 4, 5), 0x00_FF00);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_a_colormap_that_ignores_the_height_is_shared_up_a_column() {
    let root = pack(&[
        (
            "assets/mypack/polytone/colormaps/flat.png",
            png_row(&[[1, 2, 3, 255]]),
        ),
        (
            "assets/mypack/polytone/colormaps/flat.json",
            br#"{"x_axis": "biome_id", "y_axis": "r.noise(o.x/60, o.z/60)"}"#.to_vec(),
        ),
        (
            "assets/mypack/polytone/colormaps/tall.png",
            png_row(&[[1, 2, 3, 255]]),
        ),
        (
            "assets/mypack/polytone/colormaps/tall.json",
            br#"{"y_axis": "y_level"}"#.to_vec(),
        ),
    ]);
    let load = |id| {
        crate::environment::Colormap::load(
            &sunrise_assets::resource_source::ResourceSource::directory(root.clone()),
            id,
        )
        .unwrap()
    };
    assert!(load("mypack:flat").column);
    assert!(!load("mypack:tall").column);
    std::fs::remove_dir_all(root).unwrap();
}

/// Times a section's colormap tints with the freepack's kind of grass colormap (a biome id
/// column and a noise row) over the default Biome Blend: `cargo test --release ... -- --ignored
/// --nocapture colormap_tint_cost`.
#[test]
#[ignore = "timing, not a check"]
fn colormap_tint_cost() {
    const RADIUS: i32 = 2;
    const LAYERS: i32 = 16;
    let biomes = Biomes::from_jsons(&[(
        "minecraft:plains",
        serde_json::json!({"effects": {"water_color": 0x3F76E4}}),
    )]);
    let pixels: Vec<[u8; 4]> = (0..16).map(|i| [i * 16, 200, 64, 255]).collect();
    let root = pack(&[
        ("assets/mypack/polytone/colormaps/grass.png", png_row(&pixels)),
        (
            "assets/mypack/polytone/colormaps/grass.json",
            br#"{"x_axis": "biome_id", "y_axis": "0.5+(r.noise(o.x/60,5+o.z/60)*0.55)", "biome_id_mapper": {"minecraft:plains": 1, "texture_size": 16}}"#
                .to_vec(),
        ),
    ]);
    let colormaps = vec![Arc::new(
        crate::environment::Colormap::load(
            &sunrise_assets::resource_source::ResourceSource::directory(root.clone()),
            "mypack:grass",
        )
        .unwrap(),
    )];
    let chunks: Vec<Vec<Chunk>> = (0..3)
        .map(|rz| (0..3).map(|rx| filled(rx - 1, rz - 1, 0)).collect())
        .collect();
    let region: [[Option<&Chunk>; 3]; 3] =
        std::array::from_fn(|rz| std::array::from_fn(|rx| Some(&chunks[rz][rx])));
    let rounds = 50;
    let start = std::time::Instant::now();
    let mut check = 0u64;
    for _ in 0..rounds {
        let mut tints = Tints::new(&region, &biomes, RADIUS, [0, 0, 64]);
        tints.colormaps = &colormaps;
        for y in 0..LAYERS {
            for z in 0..16 {
                for x in 0..16 {
                    check += u64::from(tints.colormap(0, x, y, z).unwrap_or(0));
                }
            }
        }
    }
    let per = start.elapsed() / rounds;
    println!("{LAYERS} layers of 256 blended colormap tints: {per:?} (checksum {check})");
    std::fs::remove_dir_all(root).unwrap();
}
