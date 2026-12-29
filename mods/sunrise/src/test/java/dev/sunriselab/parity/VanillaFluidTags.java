package dev.sunriselab.parity;

import java.lang.reflect.Modifier;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.tags.FluidTags;
import net.minecraft.tags.TagKey;
import net.minecraft.tags.TagLoader;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.Fluids;

/** The vanilla data pack's fluid tags: every tag holds water, except #lava. */
final class VanillaFluidTags {
    private VanillaFluidTags() {}

    @SuppressWarnings("unchecked")
    static void bind() throws ReflectiveOperationException {
        Map<TagKey<Fluid>, List<Holder<Fluid>>> tags = new HashMap<>();
        for (var field : FluidTags.class.getDeclaredFields()) {
            if (!Modifier.isStatic(field.getModifiers()) || field.getType() != TagKey.class) continue;
            var key = (TagKey<Fluid>) field.get(null);
            tags.put(key, List.of((key == FluidTags.LAVA ? Fluids.LAVA : Fluids.WATER).builtInRegistryHolder()));
        }
        BuiltInRegistries.FLUID.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID, tags)).apply();
    }
}
