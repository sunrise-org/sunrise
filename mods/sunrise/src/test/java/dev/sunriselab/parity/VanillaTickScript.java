package dev.sunriselab.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.blaze3d.platform.InputConstants;
import com.mojang.blaze3d.platform.Window;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.client.KeyMapping;
import net.minecraft.client.Minecraft;
import net.minecraft.client.MouseHandler;
import net.minecraft.client.Options;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.tutorial.Tutorial;
import net.minecraft.world.inventory.AbstractContainerMenu;
import net.minecraft.world.inventory.ContainerInput;
import net.minecraft.world.phys.HitResult;
import org.lwjgl.sdl.SDLEvents;
import org.lwjgl.sdl.SDLKeyboard;
import org.lwjgl.sdl.SDLMouse;
import org.lwjgl.sdl.SDLVideo;

/**
 * The vanilla 26.3 client playing a tick-indexed script, for tools/test_wire_stream_parity.py: the same
 * script Sunrise plays under SUNRISE_TICK_SCRIPT, so the two clients' serverbound streams can be compared
 * tick by tick. It runs net.minecraft.client.main.Main unchanged; the script's lines act at a fixed point of
 * Minecraft.tick, after MultiPlayerGameMode.tick and the pick, before handleKeybinds (the client's Tutorial
 * is replaced by one whose onLookAt, called there every tick, plays the lines first). Key and mouse lines go
 * through KeyMapping as KeyboardHandler.keyPress and MouseHandler.onButton put them there, so everything
 * the keys do is vanilla's own code.
 *
 * stdin: "run PATH" plays the scenario in PATH (JSON {"name", "ticks", "steps": {"TICK": [LINE...]}}) from
 * the next tick: its first tick sends the command /wire-mark, which marks it in the capture. It prints
 * "[VanillaTickScript] done NAME" when the scenario's ticks have run. "where" prints the position.
 *
 * Lines (sunrise-ctl's words): key NAME down|up|tap, mouse left|right down|up|click, look YAW PITCH, mouse-move DX DY, menu-button N,
 * click-slot SLOT [right] [shift] (the menu's slot id), command TEXT, close.
 */
public final class VanillaTickScript {
    private static final String TAG = "[VanillaTickScript] ";
    private static final Map<String, Integer> KEYS = new HashMap<>();

    static {
        // SDL scancodes (InputConstants' names), as the default key mappings use them.
        KEYS.put("w", InputConstants.KEY_W);
        KEYS.put("a", InputConstants.KEY_A);
        KEYS.put("s", InputConstants.KEY_S);
        KEYS.put("d", InputConstants.KEY_D);
        KEYS.put("space", InputConstants.KEY_SPACE);
        KEYS.put("shift", InputConstants.KEY_LSHIFT);
        KEYS.put("ctrl", InputConstants.KEY_LCONTROL);
        KEYS.put("e", InputConstants.KEY_E);
        KEYS.put("q", InputConstants.KEY_Q);
        KEYS.put("f", InputConstants.KEY_F);
        KEYS.put("esc", InputConstants.KEY_ESCAPE);
        KEYS.put("l", InputConstants.KEY_L);
        for (int i = 1; i <= 9; i++) {
            KEYS.put(Integer.toString(i), InputConstants.KEY_1 + i - 1);
        }
    }

    private static volatile Script pending;
    private static Script running;
    private static int tick;

    private record Script(String name, String id, int ticks, Map<Integer, List<String>> steps, Path path) {}

    private static final class ScriptError extends RuntimeException {
        ScriptError(String message) {
            super(message);
        }
    }

    public static void main(String[] args) throws Exception {
        Thread reader = new Thread(VanillaTickScript::read, "sunrise-vanilla-tick-script");
        reader.setDaemon(true);
        reader.start();
        net.minecraft.client.main.Main.main(args);
    }

    private static void read() {
        try {
            noticeFocus(waitForWindow());
            Minecraft mc = waitForPlayer();
            mc.execute(() -> install(mc));
            BufferedReader in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
            for (String line; (line = in.readLine()) != null; ) {
                String[] words = line.trim().split("\\s+", 2);
                switch (words[0]) {
                    case "run" -> pending = load(Path.of(words[1]));
                    case "quit" -> mc.execute(mc::stop);
                    case "where" -> mc.execute(() -> System.out.println(TAG + "at " + mc.player.getX() + " "
                            + mc.player.getY() + " " + mc.player.getZ() + " " + mc.player.getYRot() + " "
                            + mc.player.getXRot()));
                    default -> System.out.println(TAG + "unknown: " + line);
                }
            }
        } catch (Throwable t) {
            t.printStackTrace();
        }
    }

    private static Script load(Path path) throws Exception {
        JsonObject json = JsonParser.parseString(Files.readString(path)).getAsJsonObject();
        Map<Integer, List<String>> steps = new HashMap<>();
        for (Map.Entry<String, JsonElement> e : json.getAsJsonObject("steps").entrySet()) {
            List<String> lines = new ArrayList<>();
            for (JsonElement l : (JsonArray) e.getValue()) {
                lines.add(l.getAsString());
            }
            steps.put(Integer.parseInt(e.getKey()), lines);
        }
        String id = json.has("id") ? json.get("id").getAsString() : null;
        return new Script(json.get("name").getAsString(), id, json.get("ticks").getAsInt(), steps, path);
    }

    private static Minecraft waitForWindow() throws InterruptedException {
        while (true) {
            Minecraft mc = Minecraft.getInstance();
            if (mc != null && mc.getWindow() != null) {
                return mc;
            }
            Thread.sleep(20);
        }
    }

    /**
     * Window.focused starts true and changes only on SDL's focus events, which a window shown in the
     * background (SDL_WINDOW_ACTIVATE_WHEN_SHOWN=0) never gets until someone clicks it: the join's
     * MouseHandler.grabMouse would take that for focus and warp the person's pointer to its middle. Long
     * before the join (resources still load), it learns from SDL whether it has the focus.
     */
    private static void noticeFocus(Minecraft mc) {
        mc.execute(() -> {
            Window window = mc.getWindow();
            boolean focused = (SDLVideo.SDL_GetWindowFlags(window.handle()) & SDLVideo.SDL_WINDOW_INPUT_FOCUS) != 0;
            try {
                Method onFocus = Window.class.getDeclaredMethod("onFocus", boolean.class);
                onFocus.setAccessible(true);
                onFocus.invoke(window, focused);
            } catch (ReflectiveOperationException e) {
                throw new IllegalStateException(e);
            }
        });
    }

    private static Minecraft waitForPlayer() throws InterruptedException {
        while (true) {
            Thread.sleep(250);
            Minecraft mc = Minecraft.getInstance();
            if (mc != null && mc.player != null && mc.level != null && mc.gui.screen() == null) {
                return mc;
            }
        }
    }

    /** Replace the client's Tutorial with one that plays the script; the mouse counts as grabbed. */
    private static void install(Minecraft mc) {
        try {
            Field tutorial = Minecraft.class.getDeclaredField("tutorial");
            tutorial.setAccessible(true);
            tutorial.set(mc, new Hook(mc, mc.options));
            ignorePeople(mc);
            Field mouse = Minecraft.class.getDeclaredField("mouseHandler");
            mouse.setAccessible(true);
            mouse.set(mc, new FlagMouse(mc));
            grab(mc);
            System.out.println(TAG + "ready");
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException(e);
        }
    }

    /**
     * Only the script plays this client. Away from Linux's virtual screen its window is on the person's
     * desktop, where the forced grab turns the view with any mouse move: SDL drops the keyboard, mouse and
     * text events (the script's lines never go through them), and what was held already lets go. A pointer
     * the join took (MouseHandler.grabMouse, when the window had the focus) goes back to the person, where
     * it is: the grab flag stays set, so nothing takes it again. Nor does a resize: Window.onResize grabs and
     * warps the pointer again whenever the flag is set, so SDL drops the window's resize events too (its
     * pixel-size events, which resize the frame, still come).
     */
    private static void ignorePeople(Minecraft mc) {
        for (int type : new int[] {SDLEvents.SDL_EVENT_KEY_DOWN, SDLEvents.SDL_EVENT_KEY_UP,
                SDLEvents.SDL_EVENT_TEXT_EDITING, SDLEvents.SDL_EVENT_TEXT_INPUT, SDLEvents.SDL_EVENT_MOUSE_MOTION,
                SDLEvents.SDL_EVENT_MOUSE_BUTTON_DOWN, SDLEvents.SDL_EVENT_MOUSE_BUTTON_UP,
                SDLEvents.SDL_EVENT_MOUSE_WHEEL, SDLEvents.SDL_EVENT_WINDOW_RESIZED}) {
            SDLEvents.SDL_SetEventEnabled(type, false);
        }
        SDLMouse.SDL_SetWindowRelativeMouseMode(mc.getWindow().handle(), false);
        KeyMapping.releaseAll();
    }

    /**
     * MouseHandler.grabMouse's flag only: an unfocused window on a virtual screen never grabs, and
     * Minecraft.continueAttack and MouseHandler.onButton read it.
     */
    private static void grab(Minecraft mc) {
        setGrabbed(mc.mouseHandler, true);
    }

    private static void setGrabbed(MouseHandler mouse, boolean grabbed) {
        try {
            Field field = MouseHandler.class.getDeclaredField("mouseGrabbed");
            field.setAccessible(true);
            field.setBoolean(mouse, grabbed);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException(e);
        }
    }

    /**
     * The grab as that flag and nothing more. Vanilla's grabMouse and releaseMouse take, hide and warp the
     * system pointer, which is the person's: releaseMouse warps it to the window's middle whenever a screen
     * opens (the inventory, a chest), focused or not. grabMouse does nothing here, as in an unfocused window.
     */
    private static final class FlagMouse extends MouseHandler {
        FlagMouse(Minecraft mc) {
            super(mc);
        }

        @Override
        public void grabMouse() {
        }

        @Override
        public void releaseMouse() {
            setGrabbed(this, false);
        }
    }

    private static final class Hook extends Tutorial {
        private final Minecraft mc;

        Hook(Minecraft mc, Options options) {
            super(mc, options);
            this.mc = mc;
        }

        @Override
        public void onLookAt(final ClientLevel level, final HitResult hit) {
            super.onLookAt(level, hit);
            step(mc);
        }
    }

    private static void step(Minecraft mc) {
        if (running == null) {
            if (pending == null) {
                return;
            }
            running = pending;
            pending = null;
            tick = 0;
            setNativeModifier(224, false);
            setNativeModifier(225, false);
            mc.player.connection.sendCommand(running.id() != null ? "wire-mark " + running.id() : "wire-mark");
        }
        try {
            grab(mc);
            for (String line : running.steps().getOrDefault(tick, List.of())) {
                try {
                    apply(mc, line.trim().split("\\s+"));
                } catch (ScriptError e) {
                    throw new ScriptError(line.trim() + ": " + e.getMessage());
                }
            }
        } catch (ReflectiveOperationException | RuntimeException e) {
            fail(running, e.getMessage() == null ? e.toString() : e.getMessage());
            running = null;
            return;
        }
        tick++;
        if (tick > running.ticks()) {
            System.out.println(TAG + "done " + running.name());
            running = null;
        }
    }

    private static void fail(Script script, String why) {
        System.out.println(TAG + "error " + script.name() + ": " + why);
        System.out.flush();
        String file = script.path().getFileName().toString();
        int dot = file.lastIndexOf('.');
        Path error = script.path().resolveSibling((dot > 0 ? file.substring(0, dot) : file) + ".error");
        try {
            Files.writeString(error, why + "\n", StandardCharsets.UTF_8);
        } catch (java.io.IOException e) {
            System.out.println(TAG + "could not write " + error + ": " + e);
        }
    }

    /** SDL's live scancode state: `Minecraft.hasControlDown`/`hasShiftDown` read it, as a physical key sets it. */
    private static void setNativeModifier(int scancode, boolean down) {
        ByteBuffer state = SDLKeyboard.SDL_GetKeyboardState();
        if (state != null && scancode < state.capacity()) {
            state.put(scancode, (byte) (down ? 1 : 0));
        }
    }

    private static void apply(Minecraft mc, String[] w) throws ReflectiveOperationException {
        if (w.length == 0 || w[0].isEmpty()) {
            throw new ScriptError("empty line");
        }
        Screen screen = mc.gui.screen();
        switch (w[0]) {
            case "key" -> {
                if (w.length < 3) {
                    throw new ScriptError("key takes KEY ACTION");
                }
                String name = w[1];
                String action = w[2];
                if (!action.equals("down") && !action.equals("up") && !action.equals("tap")
                        && !action.equals("repeat")) {
                    throw new ScriptError("key action must be down, up, tap or repeat, not " + action);
                }
                Integer scancode = KEYS.get(name);
                if (scancode == null) {
                    throw new ScriptError("unknown key " + name);
                }
                InputConstants.Key key = InputConstants.Type.KEYBOARD.getOrCreate(scancode);
                boolean down = !action.equals("up");
                boolean modifier = name.equals("ctrl") || name.equals("shift");
                int modifierScan = name.equals("ctrl") ? 224 : 225;
                if (modifier) {
                    setNativeModifier(modifierScan, down);
                }
                try {
                    if (screen != null) {
                        // KeyboardHandler.keyPress hands the open screen the press: the inventory key and Escape close a container screen (AbstractContainerScreen.keyPressed, onClose).
                        if (down && (name.equals("e") || name.equals("esc"))) {
                            screen.onClose();
                        }
                        return;
                    }
                    if (down && name.equals("esc")) {
                        // Escape is no key mapping: KeyboardHandler.keyPress pauses with no screen open.
                        mc.pauseGame(false);
                        return;
                    }
                    if (down) {
                        KeyMapping.set(key, true);
                        KeyMapping.click(key);
                    }
                    if (!action.equals("down")) {
                        KeyMapping.set(key, false);
                    }
                } finally {
                    if (modifier && action.equals("tap")) {
                        setNativeModifier(modifierScan, false);
                    }
                }
            }
            case "mouse" -> {
                if (w.length < 3) {
                    throw new ScriptError("mouse takes BUTTON ACTION");
                }
                String action = w[2];
                if (!action.equals("down") && !action.equals("up") && !action.equals("click")
                        && !action.equals("tap")) {
                    throw new ScriptError("mouse action must be down, up or click, not " + action);
                }
                int button = switch (w[1]) {
                    case "left" -> InputConstants.MOUSE_BUTTON_LEFT;
                    case "middle" -> InputConstants.MOUSE_BUTTON_MIDDLE;
                    case "right" -> InputConstants.MOUSE_BUTTON_RIGHT;
                    default -> throw new ScriptError("unknown mouse button " + w[1]);
                };
                if (screen != null) {
                    return;
                }
                InputConstants.Key key = InputConstants.Type.MOUSE.getOrCreate(button);
                boolean down = !action.equals("up");
                if (down) {
                    KeyMapping.set(key, true);
                    KeyMapping.click(key);
                }
                if (!action.equals("down")) {
                    KeyMapping.set(key, false);
                }
            }
            case "look" -> {
                if (w.length < 3 || mc.player == null) {
                    throw new ScriptError("look takes YAW PITCH in a world");
                }
                try {
                    mc.player.setYRot(Float.parseFloat(w[1]));
                    mc.player.setXRot(Float.parseFloat(w[2]));
                } catch (NumberFormatException e) {
                    throw new ScriptError("look takes numbers: " + e.getMessage());
                }
                // A turn between frames comes before the tick's pick: pick again from the new view.
                Method pick = Minecraft.class.getDeclaredMethod("pick", float.class);
                pick.setAccessible(true);
                pick.invoke(mc, 1.0F);
            }
            case "menu-button" -> {
                if (w.length < 2) {
                    throw new ScriptError("menu-button takes N");
                }
                int button;
                try {
                    button = Integer.parseInt(w[1]);
                } catch (NumberFormatException e) {
                    throw new ScriptError("menu-button takes a number");
                }
                if (screen == null || mc.player == null) {
                    throw new ScriptError("menu-button: no menu screen is open");
                }
                AbstractContainerMenu menu = mc.player.containerMenu;
                if (!menu.clickMenuButton(mc.player, button)) {
                    throw new ScriptError("menu-button " + button + ": the open menu took no such button");
                }
                mc.gameMode.handleInventoryButtonClick(menu.containerId, button);
            }
            case "mouse-move" -> {
                if (w.length < 3) {
                    throw new ScriptError("mouse-move takes DX DY");
                }
                double dx, dy;
                try {
                    dx = Double.parseDouble(w[1]);
                    dy = Double.parseDouble(w[2]);
                } catch (NumberFormatException e) {
                    throw new ScriptError("mouse-move takes numbers: " + e.getMessage());
                }
                MouseHandler mouse = mc.mouseHandler;
                for (String name : new String[] {"accumulatedDX", "accumulatedDY"}) {
                    Field field = MouseHandler.class.getDeclaredField(name);
                    field.setAccessible(true);
                    double delta = name.endsWith("X") ? dx : dy;
                    field.setDouble(mouse, field.getDouble(mouse) + delta);
                }
                Field grabbed = MouseHandler.class.getDeclaredField("mouseGrabbed");
                grabbed.setAccessible(true);
                grabbed.setBoolean(mouse, true);
                Field focused = com.mojang.blaze3d.platform.Window.class.getDeclaredField("focused");
                focused.setAccessible(true);
                focused.setBoolean(mc.getWindow(), true);
            }
            case "click-slot" -> {
                if (w.length < 2 || mc.player == null) {
                    throw new ScriptError("click-slot takes SLOT in a world");
                }
                if (screen == null
                        || !(screen instanceof net.minecraft.client.gui.screens.inventory.AbstractContainerScreen)) {
                    throw new ScriptError("click-slot: no container screen is open");
                }
                int slot;
                try {
                    slot = Integer.parseInt(w[1]);
                } catch (NumberFormatException e) {
                    throw new ScriptError("click-slot takes a slot number");
                }
                int count = mc.player.containerMenu.slots.size();
                if (slot != -999 && (slot < 0 || slot >= count)) {
                    throw new ScriptError("click-slot " + slot + ": the open menu has " + count + " slots");
                }
                List<String> rest = List.of(w).subList(2, w.length);
                ContainerInput input = rest.contains("shift") ? ContainerInput.QUICK_MOVE : ContainerInput.PICKUP;
                int button = rest.contains("right") ? 1 : 0;
                for (String word : rest) {
                    boolean named = false;
                    for (ContainerInput namedInput : ContainerInput.values()) {
                        if (namedInput.name().equals(word)) {
                            input = namedInput;
                            named = true;
                        }
                    }
                    if (!named && !word.equals("right") && !word.equals("shift")
                            && !word.matches("b-?[0-9]+")) {
                        throw new ScriptError("click-slot: unknown input " + word);
                    }
                    if (word.matches("b-?[0-9]+")) {
                        button = Integer.parseInt(word.substring(1));
                    }
                }
                mc.gameMode.handleContainerInput(mc.player.containerMenu.containerId, slot, button, input, mc.player);
            }
            case "command" -> {
                String text = String.join(" ", List.of(w).subList(1, w.length)).trim();
                if (text.isEmpty()) {
                    throw new ScriptError("command takes a command");
                }
                mc.player.connection.sendCommand(text);
            }
            case "respawn" -> {
                if (mc.player == null || !mc.player.isDeadOrDying()) {
                    throw new ScriptError("respawn: the player is not dead");
                }
                mc.player.respawn();
            }
            case "chat" -> {
                String text = String.join(" ", List.of(w).subList(1, w.length)).trim();
                if (text.isEmpty()) {
                    throw new ScriptError("chat takes a message");
                }
                if (text.startsWith("/")) {
                    mc.player.connection.sendCommand(text.substring(1));
                } else {
                    mc.player.connection.sendChat(text);
                }
            }
            case "close" -> {
                if (screen == null) {
                    throw new ScriptError("close: no screen is open");
                }
                screen.onClose();
            }
            case "select-trade" -> {
                if (w.length < 2) {
                    throw new ScriptError("select-trade takes N");
                }
                int offer;
                try {
                    offer = Integer.parseInt(w[1]);
                } catch (NumberFormatException e) {
                    throw new ScriptError("select-trade takes a number");
                }
                if (offer < 0) {
                    throw new ScriptError("select-trade " + offer + ": negative offer");
                }
                if (!(screen instanceof net.minecraft.client.gui.screens.inventory.MerchantScreen)) {
                    throw new ScriptError("select-trade: no merchant screen is open");
                }
                Field shop = screen.getClass().getDeclaredField("shopItem");
                shop.setAccessible(true);
                shop.setInt(screen, offer);
                Method press = screen.getClass().getDeclaredMethod("postButtonClick");
                press.setAccessible(true);
                press.invoke(screen);
            }
            case "beacon" -> {
                if (w.length < 2) {
                    throw new ScriptError("beacon takes EFFECT");
                }
                if (!(screen instanceof net.minecraft.client.gui.screens.inventory.BeaconScreen)) {
                    throw new ScriptError("beacon: no beacon screen is open");
                }
                var effect = net.minecraft.core.registries.BuiltInRegistries.MOB_EFFECT
                    .get(net.minecraft.resources.Identifier.withDefaultNamespace(w[1])).orElse(null);
                if (effect == null) {
                    throw new ScriptError("beacon " + w[1] + ": not a beacon power");
                }
                mc.getConnection().send(new net.minecraft.network.protocol.game.ServerboundSetBeaconPacket(
                    java.util.Optional.<net.minecraft.core.Holder<net.minecraft.world.effect.MobEffect>>of(effect),
                    java.util.Optional.empty()));
                mc.player.closeContainer();
            }
            case "open-stats" -> {
                if (mc.player == null) {
                    throw new ScriptError("open-stats: no world is open");
                }
                if (screen != null && !(screen instanceof net.minecraft.client.gui.screens.PauseScreen)) {
                    throw new ScriptError("open-stats: cannot open statistics from this screen");
                }
                Screen back = screen != null ? screen : new net.minecraft.client.gui.screens.PauseScreen(true);
                mc.gui.setScreen(new net.minecraft.client.gui.screens.achievement.StatsScreen(back, mc.player.getStats()));
                if (!(mc.gui.screen() instanceof net.minecraft.client.gui.screens.achievement.StatsScreen)) {
                    throw new ScriptError("open-stats: the statistics screen did not open");
                }
            }
            default -> throw new ScriptError("unknown line: " + String.join(" ", w));
        }
    }
}
