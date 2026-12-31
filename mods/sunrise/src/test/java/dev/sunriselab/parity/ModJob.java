package dev.sunriselab.parity;

import com.google.common.collect.ImmutableSet;
import it.unimi.dsi.fastutil.ints.Int2ObjectMap;
import java.lang.reflect.Field;
import java.util.Map;
import java.util.Set;
import net.minecraft.ChatFormatting;
import net.minecraft.core.Holder;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.Registry;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.chat.Component;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.sounds.SoundEvents;
import net.minecraft.world.entity.ai.village.poi.PoiType;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.entity.npc.villager.VillagerProfession;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;

/**
 * The vanilla dedicated server with a mod's villager job, {@code shop:clerk}, and its work site, a bookshelf: the
 * Java side of tools/test_villager_mod_job_parity.py.
 */
public final class ModJob {
    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        register();
        net.minecraft.server.Main.main(args);
    }

    /** The job and its work site, for a server and for a client that joins it. */
    static void register() throws Exception {
        ResourceKey<PoiType> desk = ResourceKey.create(Registries.POINT_OF_INTEREST_TYPE, shop("desk"));
        Set<BlockState> states = Set.copyOf(Blocks.BOOKSHELF.getStateDefinition().getPossibleStates());
        Holder<PoiType> site = add(BuiltInRegistries.POINT_OF_INTEREST_TYPE, desk, new PoiType(states, 2, 2));
        Field byState = field(PoiTypes.class, "TYPE_BY_STATE");
        @SuppressWarnings("unchecked")
        Map<BlockState, Holder<PoiType>> types = (Map<BlockState, Holder<PoiType>>) byState.get(null);
        for (BlockState state : states) types.put(state, site);
        add(BuiltInRegistries.VILLAGER_PROFESSION, ResourceKey.create(Registries.VILLAGER_PROFESSION, shop("clerk")),
            new VillagerProfession(Component.literal("Shop Clerk").withStyle(ChatFormatting.GOLD), poi -> poi.is(desk), poi -> poi.is(desk),
                ImmutableSet.of(), ImmutableSet.of(), SoundEvents.ANVIL_USE,
                Int2ObjectMap.ofEntries(Int2ObjectMap.entry(1, ResourceKey.create(Registries.TRADE_SET, shop("clerk"))))));
    }

    private static Identifier shop(String path) {
        return Identifier.fromNamespaceAndPath("shop", path);
    }

    /** Built-in registries close at bootstrap; a mod loader registers before that. */
    private static <T> Holder<T> add(Registry<T> registry, ResourceKey<T> key, T value) throws Exception {
        Field frozen = field(MappedRegistry.class, "frozen");
        frozen.setBoolean(registry, false);
        Holder<T> holder = Registry.registerForHolder(registry, key, value);
        // What closing the registry does for the ones before.
        var bind = Holder.Reference.class.getDeclaredMethod("bindValue", Object.class);
        bind.setAccessible(true);
        bind.invoke(holder, value);
        frozen.setBoolean(registry, true);
        var refresh = MappedRegistry.class.getDeclaredMethod("refreshTagsInHolders");
        refresh.setAccessible(true);
        refresh.invoke(registry);
        return holder;
    }

    private static Field field(Class<?> owner, String name) throws Exception {
        Field field = owner.getDeclaredField(name);
        field.setAccessible(true);
        return field;
    }
}
