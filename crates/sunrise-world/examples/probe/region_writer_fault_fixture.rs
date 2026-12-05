use std::{
    fs,
    io::{self, BufRead, Write},
    path::Path,
};

use sunrise_core::{nbt::Limits, position::ChunkPos};
use sunrise_world::{
    compression::Compression,
    region::{ChunkRecord, RegionFile},
};

fn read(region: Option<&mut RegionFile>, pos: ChunkPos, output: &Path) -> io::Result<String> {
    let Some(file) = region else {
        return Ok("absent".into());
    };
    let referenced = file.chunks().any(|(slot, _)| slot == pos);
    let Some(record) = file.read(pos)? else {
        return Ok(if referenced { "read-failure" } else { "absent" }.into());
    };
    let limits = Limits::default();
    let nbt = if record.nbt(limits).is_ok() {
        "nbt"
    } else {
        "invalid-nbt"
    };
    fs::write(output.with_extension("stored"), &record.compressed)?;
    let mut bytes = Vec::new();
    let stream = if record
        .compression
        .decode_into(&record.compressed, limits.max_bytes, &mut bytes)
        .is_ok()
    {
        "decoded"
    } else {
        "decode-error"
    };
    fs::write(output, bytes)?;
    Ok(format!("{stream} {nbt} codec={}", record.compression as u8))
}

pub(super) fn main() -> io::Result<()> {
    let mut region = None;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let fields: Vec<_> = line.split('\t').collect();
        let [
            step,
            action,
            dir,
            slot,
            codec,
            timestamp,
            input,
            output,
            mode,
        ] = fields[..]
        else {
            return Err(io::Error::other("invalid fixture command"));
        };
        println!("@step {step}");
        io::stdout().flush()?;
        let slot: i32 = slot.parse().expect("slot");
        let pos = ChunkPos {
            x: slot % 32,
            z: slot / 32,
        };
        let path = Path::new(dir).join("r.0.0.mca");
        let timestamp = timestamp.parse().expect("timestamp");
        let result: io::Result<String> = (|| {
            match action {
                "open" => match RegionFile::open_writable(&path, !mode.ends_with("existing")) {
                    Ok(file) => region = Some(file),
                    Err(e) if e.kind() == io::ErrorKind::NotFound && mode == "existing" => {
                        return Ok("missing-region".into());
                    }
                    Err(e) => return Err(e),
                },
                "fresh" => {
                    let mut file = match RegionFile::open(&path) {
                        Ok(file) => Some(file),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                        Err(e) => return Err(e),
                    };
                    return read(file.as_mut(), pos, Path::new(output));
                }
                "cached" => return read(region.as_mut(), pos, Path::new(output)),
                "write" | "stream" => region.as_mut().expect("open handle").write(
                    pos,
                    &ChunkRecord {
                        compression: Compression::try_from(codec.parse::<u8>().expect("codec"))?,
                        compressed: fs::read(input)?,
                        timestamp,
                    },
                )?,
                "storage-clear" => match RegionFile::open_writable(&path, false) {
                    Ok(mut file) => {
                        file.clear(pos, timestamp)?;
                        file.close()?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Ok("skipped-clear".into());
                    }
                    Err(e) => return Err(e),
                },
                "clear" => {
                    region
                        .as_mut()
                        .expect("open handle")
                        .clear(pos, timestamp)?;
                }
                "flush" => region.as_ref().expect("open handle").sync_all()?,
                "sync" => region.as_ref().expect("open handle").sync()?,
                "close" => {
                    if let Some(file) = region.take() {
                        file.close()?;
                    }
                }
                _ => return Err(io::Error::other("unknown fixture command")),
            }
            Ok("ok".into())
        })();
        match result {
            Ok(value) => println!("@result {step} {value}"),
            Err(error) => println!(
                "@result {step} error {}",
                error.to_string().replace('\n', " ")
            ),
        }
        io::stdout().flush()?;
    }
    Ok(())
}
