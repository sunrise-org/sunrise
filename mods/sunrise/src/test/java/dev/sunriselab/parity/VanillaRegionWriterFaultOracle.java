package dev.sunriselab.parity;

import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.ReportedNbtException;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.world.level.chunk.storage.RegionFile;
import net.minecraft.world.level.chunk.storage.RegionFileStorage;
import net.minecraft.world.level.chunk.storage.RegionFileVersion;
import net.minecraft.world.level.chunk.storage.RegionStorageInfo;

public final class VanillaRegionWriterFaultOracle {
    private static final RegionStorageInfo INFO = new RegionStorageInfo(
        "fixture", ResourceKey.create(Registries.DIMENSION, Identifier.withDefaultNamespace("overworld")), "chunk");

    private static final class Handle extends RegionFile {
        Handle(Path path, int codec, boolean sync) throws IOException {
            super(INFO, path, path.getParent(), RegionFileVersion.fromId(codec), sync);
        }

        void writeEncoded(ChunkPos pos, int codec, byte[] bytes) throws IOException {
            var frame = ByteBuffer.allocate(bytes.length + 5);
            frame.putInt(bytes.length + 1).put((byte) codec).put(bytes).flip();
            write(pos, frame);
        }
    }

    private Handle region;

    private static String read(RegionFile file, ChunkPos pos, Path output) throws IOException {
        if (file == null) return "absent";
        boolean referenced = file.hasChunk(pos);
        String nbt;
        try (var stream = file.getChunkDataInputStream(pos)) {
            if (stream == null) return referenced ? "read-failure" : "absent";
            NbtIo.read(stream);
            nbt = "nbt";
        } catch (IOException | ReportedNbtException e) {
            nbt = "invalid-nbt";
        }
        var decoded = new ByteArrayOutputStream();
        String result;
        try (var stream = file.getChunkDataInputStream(pos)) {
            if (stream == null) return "read-failure";
            stream.transferTo(decoded);
            result = "decoded";
        } catch (IOException e) {
            result = "decode-error";
        }
        Files.write(output, decoded.toByteArray());
        return result + " " + nbt;
    }

    private String run(String[] args) throws IOException {
        var dir = Path.of(args[2]);
        var path = dir.resolve("r.0.0.mca");
        int slot = Integer.parseInt(args[3]);
        var pos = new ChunkPos(slot % 32, slot / 32);
        int codec = Integer.parseInt(args[4]);
        boolean sync = args[8].startsWith("dsync");
        switch (args[1]) {
            case "open" -> region = new Handle(path, codec, sync);
            case "write" -> region.writeEncoded(pos, codec, Files.readAllBytes(Path.of(args[6])));
            case "stream" -> {
                try (var out = region.getChunkDataOutputStream(pos)) {
                    out.write(Files.readAllBytes(Path.of(args[6])));
                }
            }
            case "clear" -> region.clear(pos);
            case "storage-clear" -> {
                try (var storage = new RegionFileStorage(INFO, dir, sync)) {
                    storage.write(pos, null);
                }
            }
            case "cached" -> {
                return read(region, pos, Path.of(args[7]));
            }
            case "fresh" -> {
                if (Files.notExists(path)) return "absent";
                try (var file = new Handle(path, codec, false);
                     var storage = new RegionFileStorage(INFO, dir, false)) {
                    String observed = read(file, pos, Path.of(args[7]));
                    try {
                        return observed + (storage.read(pos) == null ? " storage-absent" : " storage-nbt");
                    } catch (IOException | ReportedNbtException e) {
                        return observed + " storage-error";
                    }
                }
            }
            case "flush", "sync" -> region.flush();
            case "close" -> {
                if (region != null) {
                    var closing = region;
                    region = null;
                    closing.close();
                }
            }
            default -> throw new IllegalArgumentException(args[1]);
        }
        return "ok";
    }

    public static void main(String[] ignored) throws IOException {
        var probe = new VanillaRegionWriterFaultOracle();
        var input = new BufferedReader(new InputStreamReader(System.in));
        for (String line; (line = input.readLine()) != null;) {
            String[] fields = line.split("\t", -1);
            String step = fields[0];
            System.out.println("@step " + step);
            String result;
            try {
                result = probe.run(fields);
            } catch (IOException e) {
                result = "error " + e.toString().replace('\n', ' ');
            }
            System.out.println("@result " + step + " " + result);
        }
    }
}
