# Pregeneration: `/pregen`

`/pregen` is a built-in server-side mod (`extras/mods/pregen/`, mod ID `pregen`), off by default.
Turn it on from the launcher's Sunrise Extras menu (or `mod.pregen:true` in `sunrise-mods.txt`).

It generates, lights, and saves every chunk of a square or circle ahead of players using the
general mod API (`LevelRef::request_chunk`, `LevelRef::drain_chunk_requests`, and
`SavedChunkReader`), modelled on NeoForge's `/neoforge generate` (`LEVEL_OWNERS`, permission
level 4).

```text
/pregen start <radius> [square|circle] [<x> <z>]   radius in blocks (0..=30000000); centre defaults
                                                   to the command's execution position
/pregen status                                     chunks done, skipped, rate, ETA
/pregen pause | continue                           stop scheduling new chunks, and resume
/pregen cancel                                     stop; chunks already generated stay saved
/pregen help                                       usage and dedicated-server note
```

## Dedicated servers

`/pregen` does not override vanilla's empty-server pause timer. On a dedicated server it runs
while the server is not paused; for unattended runs, set vanilla's `pause-when-empty-seconds=0`
in `server.properties` (or under `[properties]` in `server.toml`).

## Compatibility with Distant Sunrises

Pregenerated chunks enter the world through the standard `chunk_load` (`ChunkEvent.Load`) path
and are saved to region files, so Distant Sunrises builds far-terrain LOD data for pregenerated
areas automatically without any direct dependency between the two mods. `/pregen` also works
standalone without Distant Sunrises enabled.
