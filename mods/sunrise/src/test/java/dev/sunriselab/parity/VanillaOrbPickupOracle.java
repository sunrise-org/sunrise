package dev.sunriselab.parity;

import com.google.gson.*;
import java.io.*;
import java.lang.reflect.Field;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.*;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.util.RandomSource;
import net.minecraft.util.Util;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.ExperienceOrb;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;

/**
 * A player's experience orb pickup, tick by tick, on the real vanilla code: `Player.tick`'s
 * `takeXpDelay` countdown, `Player.aiStep`'s `touch(Util.getRandom(orbs, this.random))` over the
 * orbs in reach (every orb of the case, in its order, the removed left out as `getEntities`
 * does), and `ExperienceOrb.playerTouch` with its `repairPlayerItems` (Mending through
 * `EnchantmentHelper.getRandomItemWith` and `modifyDurabilityToRepairFromXp` on a real
 * enchantment registry) and `giveExperiencePoints`. The player is a `ServerPlayer` allocated
 * without a constructor: its own random seeded per case, a Mending diamond pickaxe in the main
 * hand and Mending diamond boots on the feet when the case has them, `take` (the packet) and
 * `giveExperiencePoints` recorded.
 */
public final class VanillaOrbPickupOracle {
    /** The touching player: its equipment, and the take and points recorded in order. */
    static final class Toucher extends net.minecraft.server.level.ServerPlayer {
        ItemStack main, feet;
        List<ExperienceOrb> orbs;
        List<String> events;
        int points;
        Toucher() { super(null, null, null, null); }
        @Override public ItemStack getItemBySlot(EquipmentSlot slot) {
            if (slot == EquipmentSlot.MAINHAND) return main;
            if (slot == EquipmentSlot.FEET) return feet;
            return ItemStack.EMPTY;
        }
        // LivingEntity.take: the packet to the trackers, for an entity not removed.
        @Override public void take(Entity entity, int count) {
            if (!entity.isRemoved()) events.add("take " + orbs.indexOf(entity) + " " + count);
        }
        @Override public void giveExperiencePoints(int amount) { points += amount; }
    }

    static Field field(Class<?> c, String name) throws Exception {
        var f = c.getDeclaredField(name);
        f.setAccessible(true);
        return f;
    }

    /** One output line, ended by a line feed on every platform, as the committed lines are. */
    static void line(PrintWriter out, String text) {
        out.print(text);
        out.print((char) 10);
    }

    static String damage(ItemStack stack) {
        return stack.isEmpty() ? "-" : Integer.toString(stack.getDamageValue());
    }

    public static void main(String[] args) throws Exception {
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var unsafeField = allocator.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = unsafeField.get(null);
        var allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaBlockUpdateOracle.unsafe = unsafe;
        VanillaBlockUpdateOracle.allocate = allocate;
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        var empty = new JsonObject();
        empty.add("cells", new JsonArray());
        empty.addProperty("seed", 0L);
        var level = VanillaBlockUpdateOracle.build(empty);
        level.registries = ParityData.access;
        level.server.levels = Map.of(net.minecraft.world.level.Level.OVERWORLD, level);
        VanillaBlockUpdateOracle.set(net.minecraft.world.level.Level.class, level, "random", RandomSource.create(0L));
        var mending = ParityData.lookup.lookupOrThrow(Registries.ENCHANTMENT)
            .getOrThrow(ResourceKey.create(Registries.ENCHANTMENT, Identifier.parse("minecraft:mending")));
        var random = field(Entity.class, "random");
        var entityLevel = field(Entity.class, "level");
        var count = field(ExperienceOrb.class, "count");
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[1])));
             var lines = Files.newBufferedReader(Path.of(args[0]))) {
            String line;
            while ((line = lines.readLine()) != null) {
                if (line.isBlank()) continue;
                var c = JsonParser.parseString(line).getAsJsonObject();
                var player = (Toucher) allocate.invoke(unsafe, Toucher.class);
                random.set(player, RandomSource.create(Long.parseLong(c.get("seed").getAsString())));
                entityLevel.set(player, level);
                player.events = new ArrayList<>();
                player.main = ItemStack.EMPTY;
                player.feet = ItemStack.EMPTY;
                if (!c.get("main").isJsonNull()) {
                    player.main = new ItemStack(Items.DIAMOND_PICKAXE);
                    player.main.set(DataComponents.DAMAGE, c.get("main").getAsInt());
                    player.main.enchant(mending, 1);
                }
                if (!c.get("feet").isJsonNull()) {
                    player.feet = new ItemStack(Items.DIAMOND_BOOTS);
                    player.feet.set(DataComponents.DAMAGE, c.get("feet").getAsInt());
                    player.feet.enchant(mending, 1);
                }
                player.orbs = new ArrayList<>();
                for (var o : c.getAsJsonArray("orbs")) {
                    var orb = new ExperienceOrb(level, 0.0, 64.0, 0.0, o.getAsJsonArray().get(0).getAsInt());
                    count.setInt(orb, o.getAsJsonArray().get(1).getAsInt());
                    player.orbs.add(orb);
                }
                player.takeXpDelay = c.get("delay").getAsInt();
                line(out, "case " + c.get("name").getAsString());
                for (int tick = 1; tick <= c.get("ticks").getAsInt(); tick++) {
                    // Player.tick.
                    if (player.takeXpDelay > 0) player.takeXpDelay--;
                    // Player.aiStep: the orbs in reach, then touch(Util.getRandom(orbs, this.random)).
                    var reach = new ArrayList<ExperienceOrb>();
                    for (var orb : player.orbs) if (!orb.isRemoved()) reach.add(orb);
                    var removed = new boolean[player.orbs.size()];
                    for (int i = 0; i < removed.length; i++) removed[i] = player.orbs.get(i).isRemoved();
                    player.points = 0;
                    if (!reach.isEmpty()) Util.getRandom(reach, player.getRandom()).playerTouch(player);
                    for (int i = 0; i < removed.length; i++)
                        if (!removed[i] && player.orbs.get(i).isRemoved()) player.events.add("removed " + i);
                    var orbs = new StringBuilder();
                    for (var orb : player.orbs)
                        orbs.append(' ').append(orb.isRemoved() ? "x" : orb.getValue() + ":" + count.getInt(orb));
                    line(out, "tick " + tick + " delay " + player.takeXpDelay + " events ["
                        + String.join(", ", player.events) + "] orbs" + orbs + " points " + player.points
                        + " main " + damage(player.main) + " feet " + damage(player.feet));
                    player.events.clear();
                }
                line(out, "random " + player.getRandom().nextLong());
            }
        }
        System.exit(0);
    }
}
