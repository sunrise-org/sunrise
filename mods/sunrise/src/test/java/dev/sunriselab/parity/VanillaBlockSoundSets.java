package dev.sunriselab.parity;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.serialization.JsonOps;
import com.mojang.serialization.Lifecycle;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.UncheckedIOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Comparator;
import java.util.List;
import java.util.TreeSet;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.RegistrationInfo;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.sounds.BlockSoundSet;

/** Reads 26.4's data driven block sound sets from the verified vanilla resources. */
final class VanillaBlockSoundSets {
    private VanillaBlockSoundSets() {}

    static JsonObject read(Path resourceRoot, ResourceKey<BlockSoundSet> key) throws IOException {
        Identifier id = key.identifier();
        Path file = resourceRoot.resolve("data")
                .resolve(id.getNamespace())
                .resolve("block_sound_set")
                .resolve(id.getPath() + ".json");
        try (var reader = Files.newBufferedReader(file)) {
            return JsonParser.parseReader(reader).getAsJsonObject();
        }
    }

    /** Registries whose block sound sets are the vanilla data pack's, read from the jar on the class path. */
    static RegistryAccess registries() {
        var builtIn = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        var ops = builtIn.createSerializationContext(JsonOps.INSTANCE);
        var sets = new MappedRegistry<>(Registries.BLOCK_SOUND_SET, Lifecycle.stable());
        var keys = new TreeSet<ResourceKey<BlockSoundSet>>(Comparator.comparing(key -> key.identifier().toString()));
        for (var state : Block.BLOCK_STATE_REGISTRY) state.getSounds().ifPresent(keys::add);
        for (var key : keys) {
            var id = key.identifier();
            String path = "/data/" + id.getNamespace() + "/block_sound_set/" + id.getPath() + ".json";
            try (var stream = VanillaBlockSoundSets.class.getResourceAsStream(path)) {
                if (stream == null) throw new IllegalStateException("missing " + path);
                var json = JsonParser.parseReader(new InputStreamReader(stream, StandardCharsets.UTF_8));
                sets.register(key, BlockSoundSet.DIRECT_CODEC.parse(ops, json).getOrThrow(), RegistrationInfo.BUILT_IN);
            } catch (IOException e) {
                throw new UncheckedIOException(e);
            }
        }
        return new RegistryAccess.ImmutableRegistryAccess(List.of(sets.freeze()));
    }

    static float number(JsonObject soundSet, String key, float defaultValue) {
        JsonElement value = soundSet.get(key);
        return value == null ? defaultValue : value.getAsFloat();
    }

    static String sound(JsonObject soundSet, String key) {
        JsonElement value = soundSet.get(key + "_sound");
        if (value == null) return null;
        if (value.isJsonPrimitive() && value.getAsJsonPrimitive().isString()) return value.getAsString();
        if (value.isJsonObject()) {
            JsonElement id = value.getAsJsonObject().get("sound_id");
            if (id != null && id.isJsonPrimitive() && id.getAsJsonPrimitive().isString()) return id.getAsString();
        }
        throw new IllegalArgumentException("Invalid block sound reference for " + key + ": " + value);
    }
}
