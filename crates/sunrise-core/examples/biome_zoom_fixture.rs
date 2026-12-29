//! Text transport for native biome zoom comparisons: `BiomeManager` lookups and whole upscaled chunks.
use std::{
    convert::Infallible,
    fs,
    io::{self, Write},
    path::Path,
};
use sunrise_core::{
    biome::{BiomeZoom, ChunkBiomeUpscaler, obfuscate_seed},
    paletted::{PalettedContainer, Strategy},
    position::{BlockPos, ChunkPos},
};

/// `section <index> <bits> <palette> <runs>`: ids in palette order, then `biome*blocks` runs in index order.
fn write_section(
    out: &mut impl Write,
    index: usize,
    section: &PalettedContainer,
) -> io::Result<()> {
    let (bits, palette, _) = section.to_wire();
    let palette: Vec<_> = palette.iter().map(u32::to_string).collect();
    write!(out, "section {index} {bits} {} ", palette.join(","))?;
    let mut run = (section.get(0), 0);
    for block in 0..section.strategy().entries() {
        let biome = section.get(block);
        if biome != run.0 {
            write!(out, "{}*{},", run.0, run.1)?;
            run = (biome, 0);
        }
        run.1 += 1;
    }
    writeln!(out, "{}*{}", run.0, run.1)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args().nth(1).expect("private fixture directory");
    let dir = Path::new(&arg);
    let mut out = io::BufWriter::new(fs::File::create(dir.join("rust.txt"))?);
    for line in fs::read_to_string(dir.join("inputs.txt"))?.lines() {
        let mut values = line.split_whitespace();
        match values.next().unwrap() {
            "s" => writeln!(out, "s {}", obfuscate_seed(values.next().unwrap().parse()?))?,
            "b" => {
                let seed: i64 = values.next().unwrap().parse()?;
                let xyz: Vec<i32> = values.map(str::parse).collect::<Result<_, _>>()?;
                let pos = BlockPos::new(xyz[0], xyz[1], xyz[2]);
                let [x, y, z] = BiomeZoom::new(seed).quart_at_block(pos);
                writeln!(out, "b {x} {y} {z}")?;
            }
            "u" => {
                let seed: i64 = values.next().unwrap().parse()?;
                let n: Vec<i32> = values.map(str::parse).collect::<Result<_, _>>()?;
                let [cx, cz, min_section, sections, salt, count, shift] = n[..] else {
                    return Err("u seed cx cz min_section sections salt count shift".into());
                };
                writeln!(out, "u {cx} {cz}")?;
                let (bottom, top) = (min_section * 4, (min_section + sections) * 4 - 1);
                let noise = |[x, y, z]: [i32; 3]| {
                    let y = y.clamp(bottom, top) >> shift;
                    let hash = (x >> shift)
                        .wrapping_mul(31)
                        .wrapping_add(y.wrapping_mul(7))
                        .wrapping_add((z >> shift).wrapping_mul(17))
                        .wrapping_add(salt);
                    Ok::<_, Infallible>(hash.rem_euclid(count) as u32)
                };
                let sections = sections as usize;
                let mut upscaler = ChunkBiomeUpscaler::new(
                    BiomeZoom::new(seed),
                    ChunkPos::new(cx, cz),
                    min_section,
                    sections,
                    noise,
                )?;
                for index in 0..sections {
                    write_section(
                        &mut out,
                        index,
                        &upscaler.section(index, Strategy::biomes(9)),
                    )?;
                }
            }
            _ => panic!("unknown fixture operation"),
        }
    }
    Ok(())
}
