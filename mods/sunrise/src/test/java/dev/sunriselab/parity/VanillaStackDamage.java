package dev.sunriselab.parity;

import java.util.function.Supplier;
import net.minecraft.world.item.ItemStack;

/** Durability reads of stacks whose maximum damage is negative: 26.4's Math.clamp rejects them, which reads as "range". */
final class VanillaStackDamage {
    private VanillaStackDamage() {}

    static String read(Supplier<Object> value) {
        try {
            return value.get().toString();
        } catch (IllegalArgumentException e) {
            return "range";
        }
    }

    static String damage(ItemStack s) { return read(s::getDamageValue); }
    static String damaged(ItemStack s) { return read(s::isDamaged); }
    static String broken(ItemStack s) { return read(s::isBroken); }
    static String stackable(ItemStack s) { return read(s::isStackable); }
    static String valid(ItemStack s) { return read(() -> ItemStack.validateStrict(s).isSuccess()); }
    static String breaking(ItemStack s) { return read(s::nextDamageWillBreak); }
}
