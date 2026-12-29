package dev.sunriselab.parity;

import com.google.gson.*;
import java.io.*;
import java.lang.reflect.*;
import java.nio.file.*;
import java.util.*;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.components.inventory.SlotWidget;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.client.gui.screens.inventory.AbstractContainerScreen;
import net.minecraft.core.NonNullList;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.inventory.*;

/** The actual AbstractContainerScreen.getHoveredSlot, including its padded boundaries. */
public final class VanillaSlotHoverOracle {
    public static void main(String[] args) throws Exception {
        ParityData.init();
        Class<?> u = Class.forName("sun.misc.Unsafe");
        Field field = u.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaContainerScreenOracle.unsafe = field.get(null);
        VanillaContainerScreenOracle.allocate = u.getMethod("allocateInstance", Class.class);
        Method hovered = AbstractContainerScreen.class.getDeclaredMethod("getHoveredSlot");
        hovered.setAccessible(true);
        Method setSlots = AbstractContainerScreen.class.getDeclaredMethod("setSlotWidgets", List.class);
        setSlots.setAccessible(true);
        Minecraft shell = VanillaContainerScreenOracle.alloc(Minecraft.class);
        var mouse = VanillaContainerScreenOracle.alloc(VanillaContainerScreenOracle.Mouse.class);
        VanillaContainerScreenOracle.put(shell, Minecraft.class, "mouseHandler", mouse);
        VanillaContainerScreenOracle.put(shell, Minecraft.class, "lastInputType", net.minecraft.client.InputType.MOUSE);
        Field instance = Minecraft.class.getDeclaredField("instance");
        instance.setAccessible(true);
        instance.set(null, shell);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[1])))) {
            for (String line : Files.readAllLines(Path.of(args[0]))) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                var screen = VanillaContainerScreenOracle.alloc(VanillaContainerScreenOracle.Chest.class);
                var menu = VanillaContainerScreenOracle.alloc(ChestMenu.class);
                NonNullList<Slot> slots = NonNullList.create();
                for (var entry : c.getAsJsonArray("slots")) {
                    var s = entry.getAsJsonArray();
                    Slot slot = new Slot(new SimpleContainer(1), 0, s.get(1).getAsInt(), s.get(2).getAsInt(), Slot.Section.CONTAINER);
                    slot.index = s.get(0).getAsInt();
                    slots.add(slot);
                }
                VanillaContainerScreenOracle.put(menu, AbstractContainerMenu.class, "slots", slots);
                VanillaContainerScreenOracle.put(screen, AbstractContainerScreen.class, "menu", menu);
                VanillaContainerScreenOracle.put(screen, AbstractContainerScreen.class, "slotGroups", new ArrayList<>());
                VanillaContainerScreenOracle.put(screen, Screen.class, "minecraft", shell);
                VanillaContainerScreenOracle.put(screen, Screen.class, "children", new ArrayList<>());
                VanillaContainerScreenOracle.put(screen, Screen.class, "narratables", new ArrayList<>());
                // The cases' slots are already in screen coordinates: the panel sits at the origin.
                var widgets = new ArrayList<SlotWidget>();
                for (Slot slot : slots) widgets.add(new SlotWidget(slot, shell, 176, 0, 0, SlotWidget.defaultTooltip(shell)));
                setSlots.invoke(screen, widgets);
                for (var point : c.getAsJsonArray("points")) {
                    var p = point.getAsJsonArray();
                    mouse.x = p.get(0).getAsDouble();
                    mouse.y = p.get(1).getAsDouble();
                    var widget = (SlotWidget) hovered.invoke(screen);
                    out.println(widget == null ? -1 : widget.slot().index);
                }
            }
        }
    }
}
