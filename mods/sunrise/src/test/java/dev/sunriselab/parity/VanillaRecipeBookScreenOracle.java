package dev.sunriselab.parity;

import com.google.gson.*;
import net.minecraft.client.gui.GuiPipeline;
import java.lang.reflect.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import net.minecraft.client.ClientRecipeBook;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.CycleButton;
import net.minecraft.client.gui.components.EditBox;
import net.minecraft.client.gui.components.Tooltip;
import net.minecraft.client.gui.components.WidgetSprites;
import net.minecraft.client.gui.components.WidgetTooltipHolder;
import net.minecraft.client.gui.screens.inventory.tooltip.ClientTooltipPositioner;
import net.minecraft.client.gui.screens.recipebook.*;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.player.LocalPlayer;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.chat.CommonComponents;
import net.minecraft.network.chat.Component;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.util.FormattedCharSequence;
import net.minecraft.util.Util;
import net.minecraft.util.context.ContextMap;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.inventory.Slot;
import net.minecraft.world.inventory.tooltip.TooltipComponent;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.crafting.RecipeManager;
import net.minecraft.world.item.crafting.display.RecipeDisplayEntry;
import net.minecraft.world.item.crafting.display.RecipeDisplayId;
import net.minecraft.world.item.crafting.display.SlotDisplay;
import net.minecraft.world.item.crafting.display.SlotDisplayContext;
import net.minecraft.world.level.Level;
import org.joml.Matrix3x2fStack;

/**
 * Original oracle for the recipe book's drawing (RecipeBookComponent.extractRenderState,
 * its tooltips and GhostSlots.extractRenderState): the background, the real
 * search EditBox, the tab bar's ItemTabButtons, the craftable filter CycleButton, a
 * RecipeBookPage of RecipeButtons over real RecipeCollections with its page
 * arrows and number, the OverlayRecipeComponent of a button and ghost slots,
 * each built as RecipeBookComponent.initVisuals and RecipeBookPage.init build
 * them, with the state the case gives (tab and button animations, the cycling
 * index, the search box, the mouse). Every GuiGraphicsExtractor call is recorded
 * with its pose. The hovered button's tooltip is recorded as its display stack
 * (RecipeButton.getTooltipText adds the item's own tooltip, compared elsewhere).
 */
public final class VanillaRecipeBookScreenOracle {
    static Object unsafe;
    static Method allocate;

    @SuppressWarnings("unchecked")
    static <T> T alloc(Class<T> type) throws Exception {
        return (T) allocate.invoke(unsafe, type);
    }

    static Field field(Class<?> owner, String name) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        return f;
    }

    static void put(Object target, Class<?> owner, String name, Object value) throws Exception {
        Field f = owner.getDeclaredField(name);
        long offset = (long) unsafe.getClass().getMethod("objectFieldOffset", Field.class).invoke(unsafe, f);
        Class<?> t = f.getType();
        String setter = t == int.class ? "putInt" : t == boolean.class ? "putBoolean" : t == float.class ? "putFloat" : t == long.class ? "putLong" : "putObject";
        Class<?> param = t.isPrimitive() ? t : Object.class;
        unsafe.getClass().getMethod(setter, Object.class, long.class, param).invoke(unsafe, target, offset, value);
    }

    /** A text's styled runs: [text, rgb or -1, italic]. */
    static JsonArray runs(FormattedCharSequence s) {
        var out = new JsonArray();
        StringBuilder text = new StringBuilder();
        int[] style = {Integer.MIN_VALUE, 0};
        s.accept((i, st, cp) -> {
            int color = st.getColor() == null ? -1 : st.getColor().getValue();
            int italic = st.isItalic() ? 1 : 0;
            if (text.length() > 0 && (color != style[0] || italic != style[1])) {
                var r = new JsonArray(); r.add(text.toString()); r.add(style[0]); r.add(style[1] == 1); out.add(r);
                text.setLength(0);
            }
            style[0] = color; style[1] = italic;
            text.appendCodePoint(cp);
            return true;
        });
        if (text.length() > 0) {
            var r = new JsonArray(); r.add(text.toString()); r.add(style[0]); r.add(style[1] == 1); out.add(r);
        }
        return out;
    }

    static String id(ItemStack s) { return s.isEmpty() ? "minecraft:air" : s.getItem().builtInRegistryHolder().key().identifier().toString(); }

    /** Records every GuiGraphicsExtractor call with the pose it was made under. */
    public static final class Capture extends GuiGraphicsExtractor {
        JsonArray draws = new JsonArray();
        Matrix3x2fStack stack = new Matrix3x2fStack(16);
        private Capture() { super(null, null, 0, 0); }
        /** The frame's mouse position and time, which screens read from the extractor. */
        int mouseX = -1, mouseY = -1;
        @Override public int mouseX() { return mouseSuppressed ? -1 : mouseX; }
        @Override public int mouseY() { return mouseSuppressed ? -1 : mouseY; }
        boolean mouseSuppressed;
        @Override public void extractWithoutMouse(Runnable extraction) {
            boolean before = mouseSuppressed;
            mouseSuppressed = true;
            try { extraction.run(); } finally { mouseSuppressed = before; }
        }
        @Override public float partialTicks() { return 1.0F; }
        @Override public net.minecraft.client.DeltaTracker deltaTracker() { return net.minecraft.client.DeltaTracker.ONE; }
        @Override public Matrix3x2fStack pose() { return stack; }
        @Override public void nextStratum() { add("stratum"); }
        @Override public void requestCursor(com.mojang.blaze3d.platform.cursor.CursorType type) { }
        @Override public boolean containsPointInScissor(int x, int y) { return true; }
        @Override public void enableScissor(int x0, int y0, int x1, int y1) {
            var o = add("scissor");
            o.addProperty("x0", x0); o.addProperty("y0", y0); o.addProperty("x1", x1); o.addProperty("y1", y1);
        }
        @Override public void disableScissor() { add("noscissor"); }
        JsonObject add(String type) {
            var o = new JsonObject();
            o.addProperty("t", type);
            var m = new JsonArray();
            for (float v : new float[] {stack.m00(), stack.m01(), stack.m10(), stack.m11(), stack.m20(), stack.m21()}) m.add(v);
            o.add("m", m);
            draws.add(o);
            return o;
        }
        @Override public void fill(GuiPipeline p, int x0, int y0, int x1, int y1, int color) {
            var o = add("fill");
            o.addProperty("x0", Math.min(x0, x1)); o.addProperty("y0", Math.min(y0, y1));
            o.addProperty("x1", Math.max(x0, x1)); o.addProperty("y1", Math.max(y0, y1));
            o.addProperty("color", color);
        }
        @Override public void textHighlight(int x0, int y0, int x1, int y1, boolean invert) {
            var o = add("highlight");
            o.addProperty("x0", x0); o.addProperty("y0", y0); o.addProperty("x1", x1); o.addProperty("y1", y1);
        }
        @Override public void blitSprite(GuiPipeline p, Identifier id, int x, int y, int w, int h, int color) {
            var o = add("sprite");
            o.addProperty("id", id.getPath());
            o.addProperty("x", x); o.addProperty("y", y); o.addProperty("w", w); o.addProperty("h", h);
        }
        @Override public void blit(GuiPipeline p, Identifier texture, int x, int y, float u, float v, int w, int h, int srcW, int srcH, int texW, int texH, int color) {
            var o = add("blit");
            o.addProperty("texture", texture.getPath());
            o.addProperty("x", x); o.addProperty("y", y); o.addProperty("w", w); o.addProperty("h", h);
            o.addProperty("u", u); o.addProperty("v", v); o.addProperty("tw", texW); o.addProperty("th", texH);
        }
        @Override public void text(Font font, FormattedCharSequence str, int x, int y, int color, boolean shadow) {
            var o = add("text");
            o.add("runs", runs(str));
            o.addProperty("x", x); o.addProperty("y", y); o.addProperty("color", color); o.addProperty("shadow", shadow);
        }
        @Override public void text(Font font, String str, int x, int y, int color, boolean shadow) {
            if (str != null) text(font, FormattedCharSequence.forward(str, net.minecraft.network.chat.Style.EMPTY), x, y, color, shadow);
        }
        void item(String kind, ItemStack s, int x, int y) {
            if (s.isEmpty()) return;
            var o = add(kind);
            o.addProperty("id", id(s)); o.addProperty("count", s.getCount());
            o.addProperty("x", x); o.addProperty("y", y);
        }
        @Override public void item(ItemStack s, int x, int y) { item("item", s, x, y); }
        @Override public void item(ItemStack s, int x, int y, int seed) { item("item", s, x, y); }
        @Override public void fakeItem(ItemStack s, int x, int y) { item("fake", s, x, y); }
        @Override public void fakeItem(ItemStack s, int x, int y, int seed) { item("fake", s, x, y); }
        @Override public void itemDecorations(Font font, ItemStack s, int x, int y, String count) { item("decorations", s, x, y); }
        @Override public void setTooltipForNextFrame(Font font, List<FormattedCharSequence> lines, Optional<TooltipComponent> image,
                                                     ClientTooltipPositioner positioner, int x, int y, boolean replace, Identifier style, int linesBeforeExtraSpace) {
            var o = add("tooltip");
            var a = new JsonArray();
            for (var l : lines) a.add(runs(l));
            o.add("lines", a);
        }
    }

    /** The window's text input area, which a focused EditBox moves: not tracked here. */
    static final class NoTextInput extends com.mojang.blaze3d.platform.TextInputManager {
        NoTextInput() { super(null); }
        @Override public void setTextInputArea(int x0, int y0, int x1, int y1) { }
    }

    static List<RecipeDisplayEntry> displays(RecipeManager recipes, String id) {
        List<RecipeDisplayEntry> out = new ArrayList<>();
        recipes.listDisplaysForRecipe(ResourceKey.create(Registries.RECIPE, Identifier.parse(id)), out::add);
        return out;
    }

    /** A collection of the given recipes' displays; `craftable` lists the recipes the inventory can craft. */
    @SuppressWarnings("unchecked")
    static RecipeCollection collection(RecipeManager recipes, JsonObject b) throws Exception {
        List<RecipeDisplayEntry> entries = new ArrayList<>();
        Set<RecipeDisplayId> craftable = (Set<RecipeDisplayId>) new HashSet<RecipeDisplayId>();
        for (var r : b.getAsJsonArray("recipes")) {
            var a = r.getAsJsonArray();
            for (var e : displays(recipes, a.get(0).getAsString())) {
                entries.add(e);
                if (a.get(1).getAsBoolean()) craftable.add(e.id());
            }
        }
        var c = new RecipeCollection(entries);
        ((Set<RecipeDisplayId>) field(RecipeCollection.class, "selected").get(c)).addAll(entries.stream().map(RecipeDisplayEntry::id).toList());
        ((Set<RecipeDisplayId>) field(RecipeCollection.class, "craftable").get(c)).addAll(craftable);
        return c;
    }

    /** A collection with one selected recipe, which makes its category's tab visible. */
    @SuppressWarnings("unchecked")
    static RecipeCollection selected(RecipeManager recipes) throws Exception {
        var entries = displays(recipes, "minecraft:stick");
        var c = new RecipeCollection(entries);
        ((Set<RecipeDisplayId>) field(RecipeCollection.class, "selected").get(c)).add(entries.getFirst().id());
        return c;
    }

    /** The widget's tooltip shows on this frame when hovered (its delay has passed). */
    static void settled(Object widget) throws Exception {
        var holder = (WidgetTooltipHolder) field(net.minecraft.client.gui.components.AbstractWidget.class, "tooltip").get(widget);
        put(holder, WidgetTooltipHolder.class, "wasDisplayed", true);
        put(holder, WidgetTooltipHolder.class, "displayStartTime", Util.getMillis() - 1000L);
    }

    static JsonArray run(JsonObject c, Minecraft mc, RecipeManager recipes) throws Exception {
        var g = alloc(Capture.class);
        g.draws = new JsonArray();
        g.stack = new Matrix3x2fStack(16);
        String type = c.get("type").getAsString();
        boolean furnace = !type.equals("crafting");
        int width = c.get("width").getAsInt(), height = c.get("height").getAsInt();
        int xOffset = c.get("narrow").getAsBoolean() ? 0 : 86;
        int xo = (width - 147) / 2 - xOffset, yo = (height - 166) / 2;
        int mx = c.getAsJsonArray("mouse").get(0).getAsInt(), my = c.getAsJsonArray("mouse").get(1).getAsInt();
        int index = c.get("index").getAsInt();
        SlotSelectTime time = () -> index;
        boolean filtering = c.get("filtering").getAsBoolean();
        g.mouseX = mx;
        g.mouseY = my;
        var s = c.getAsJsonObject("search");
        var search = new EditBox(mc.font, xo + 25, yo + 13, 81, 9 + 5, Component.translatable("itemGroup.search"));
        search.setMaxLength(50);
        search.setVisible(true);
        search.setTextColor(-1);
        search.setValue(s.get("value").getAsString());
        search.setHint((Component) field(RecipeBookComponent.class, "SEARCH_HINT").get(null));
        put(search, net.minecraft.client.gui.components.AbstractWidget.class, "focused", s.get("focused").getAsBoolean());
        put(search, EditBox.class, "displayPos", s.get("display").getAsInt());
        put(search, EditBox.class, "cursorPos", s.get("cursor").getAsInt());
        put(search, EditBox.class, "highlightPos", s.get("highlight").getAsInt());
        put(search, EditBox.class, "focusedTime", Util.getMillis() - s.get("blink").getAsLong());
        Class<?> tabOwner = switch (type) {
            case "crafting" -> CraftingRecipeBookComponent.class;
            case "furnace" -> net.minecraft.client.gui.screens.inventory.FurnaceScreen.class;
            case "blast_furnace" -> net.minecraft.client.gui.screens.inventory.BlastFurnaceScreen.class;
            default -> net.minecraft.client.gui.screens.inventory.SmokerScreen.class;
        };
        @SuppressWarnings("unchecked")
        var infos = (List<RecipeBookComponent.TabInfo>) field(tabOwner, "TABS").get(null);
        Component furnaceName = Component.translatable(switch (type) {
            case "furnace" -> "gui.recipebook.toggleRecipes.smeltable";
            case "blast_furnace" -> "gui.recipebook.toggleRecipes.blastable";
            default -> "gui.recipebook.toggleRecipes.smokable";
        });
        RecipeBookComponent<?> component = furnace
            ? new FurnaceRecipeBookComponent(alloc(net.minecraft.world.inventory.FurnaceMenu.class), furnaceName, infos)
            : new CraftingRecipeBookComponent(alloc(net.minecraft.world.inventory.CraftingMenu.class));
        put(component, RecipeBookComponent.class, "minecraft", mc);
        put(component, RecipeBookComponent.class, "searchBox", search);
        put(component, RecipeBookComponent.class, "time", index * 30.0F);
        component.setPosition(xo, yo);
        // updateTabs over a book whose categories hold recipes for the visible tabs only.
        var book = new ClientRecipeBook();
        var byTab = new HashMap<net.minecraft.world.item.crafting.ExtendedRecipeBookCategory, List<RecipeCollection>>();
        var shown = new ArrayList<JsonObject>();
        for (var t : c.getAsJsonArray("tabs")) shown.add(t.getAsJsonObject());
        for (var tab : shown) byTab.put(infos.get(tab.get("tab").getAsInt()).category(), List.of(selected(recipes)));
        put(book, ClientRecipeBook.class, "collectionsByTab", byTab);
        put(component, RecipeBookComponent.class, "book", book);
        Method updateTabs = RecipeBookComponent.class.getDeclaredMethod("updateTabs", boolean.class);
        updateTabs.setAccessible(true);
        var tabManager = field(RecipeBookComponent.class, "tabManager").get(component);
        for (var tab : shown) {
            if (tab.get("selected").getAsBoolean())
                put(tabManager, net.minecraft.client.gui.components.tabs.TabManager.class, "currentTab", infos.get(tab.get("tab").getAsInt()));
        }
        updateTabs.invoke(component, filtering);
        var tabBar = (net.minecraft.client.gui.components.tabs.TabNavigationBar) field(RecipeBookComponent.class, "tabBar").get(component);
        int n = 0;
        for (var child : tabBar.children()) {
            if (!(child instanceof net.minecraft.client.gui.components.ItemTabButton button)) continue;
            put(button, net.minecraft.client.gui.components.ItemTabButton.class, "animationTime", shown.get(n++).get("anim").getAsFloat());
            settled(button);
        }
        if (n != shown.size()) throw new AssertionError("the book shows " + n + " tabs of " + shown.size());
        Method name = RecipeBookComponent.class.getDeclaredMethod("getRecipeFilterName");
        name.setAccessible(true);
        Method sprites = RecipeBookComponent.class.getDeclaredMethod("getFilterButtonTextures");
        sprites.setAccessible(true);
        Component filterName = (Component) name.invoke(component);
        WidgetSprites filterSprites = (WidgetSprites) sprites.invoke(component);
        Component all = (Component) field(RecipeBookComponent.class, "ALL_RECIPES_TOOLTIP").get(null);
        var filter = CycleButton.booleanBuilder(filterName, all, filtering)
            .withTooltip(f -> f ? Tooltip.create(filterName, null) : Tooltip.create(all, null))
            .withSprite((b, f) -> filterSprites.get(f, b.isHighlighted()))
            .displayState(CycleButton.DisplayState.HIDE)
            .create(xo + 110, yo + 12, 26, 16, CommonComponents.EMPTY, (b, v) -> {});
        settled(filter);
        // RecipeBookPage.init and updateCollections.
        var page = (RecipeBookPage) field(RecipeBookComponent.class, "recipeBookPage").get(component);
        page.init(mc);
        List<RecipeCollection> collections = new ArrayList<>();
        for (var b : c.getAsJsonArray("collections")) collections.add(collection(recipes, b.getAsJsonObject()));
        put(page, RecipeBookPage.class, "currentPage", c.get("page").getAsInt());
        page.updateCollections(collections, false, filtering);
        @SuppressWarnings("unchecked")
        var buttons = (List<RecipeButton>) field(RecipeBookPage.class, "buttons").get(page);
        var anims = c.getAsJsonArray("buttonAnims");
        for (int i = 0; i < anims.size(); i++) put(buttons.get(i), RecipeButton.class, "animationTime", anims.get(i).getAsFloat());
        for (String arrow : new String[] {"forwardButton", "backButton"}) settled(field(RecipeBookPage.class, arrow).get(page));
        // initVisuals' children in their drawing order.
        @SuppressWarnings("unchecked")
        var children = (List<net.minecraft.client.gui.components.AbstractWidget>) field(RecipeBookComponent.class, "children").get(component);
        children.clear();
        children.addAll(List.of(tabBar, search, filter, page));
        var overlay = (OverlayRecipeComponent) field(RecipeBookComponent.class, "overlay").get(component);
        if (c.has("overlay")) {
            // RecipeBookComponent.tryOpenOverlay: right click on a button.
            var button = buttons.get(c.get("overlay").getAsInt());
            overlay.init(button, SlotDisplayContext.fromLevel(mc.level), filtering, page.getX() + page.getWidth() / 2, page.getY() + page.getHeight() / 2);
            page.setRecipeGridActive(false);
        }
        // The recipe button builds its item's tooltip: without a player it reads no level features or attributes.
        var player = mc.player;
        mc.player = null;
        try { component.extractRenderState(g); } finally { mc.player = player; }
        // The hovered button's tooltip.
        for (var hovered : buttons) {
            if (!hovered.isVisible() || !hovered.isHovered() || overlay.isVisible()) continue;
            // The button drew its item's tooltip: the stack stands for it.
            for (int i = g.draws.size() - 1; i >= 0; i--)
                if (g.draws.get(i).getAsJsonObject().get("t").getAsString().equals("tooltip")) g.draws.remove(i);
            var o = g.add("item_tooltip");
            o.addProperty("id", id(hovered.getDisplayStack()));
            o.addProperty("more", !hovered.isOnlyOption());
        }
        // GhostSlots.extractRenderState.
        if (c.has("ghost")) {
            var ghost = new GhostSlots(time);
            ContextMap context = SlotDisplayContext.fromLevel(mc.level);
            var container = new SimpleContainer(16);
            int i = 0;
            for (var e : c.getAsJsonArray("ghost")) {
                var gs = e.getAsJsonObject();
                var slot = new Slot(container, i++, gs.get("x").getAsInt(), gs.get("y").getAsInt(), Slot.Section.INPUT);
                List<SlotDisplay> items = new ArrayList<>();
                for (var it : gs.getAsJsonArray("items")) items.add(new SlotDisplay.ItemStackSlotDisplay(new net.minecraft.world.item.ItemStackTemplate(net.minecraft.core.registries.BuiltInRegistries.ITEM.getValue(Identifier.parse(it.getAsString())))));
                SlotDisplay display = new SlotDisplay.Composite(items);
                Method set = GhostSlots.class.getDeclaredMethod(gs.get("result").getAsBoolean() ? "setResult" : "setInput", Slot.class, ContextMap.class, SlotDisplay.class);
                set.setAccessible(true);
                set.invoke(ghost, slot, context, display);
            }
            ghost.extractRenderState(g, c.get("left").getAsInt(), c.get("top").getAsInt(), mc, c.get("big").getAsBoolean());
        }
        return g.draws;
    }

    public static void main(String[] args) throws Exception {
        ParityData.init();
        var unsafeField = Class.forName("sun.misc.Unsafe").getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = unsafeField.get(null);
        allocate = unsafe.getClass().getMethod("allocateInstance", Class.class);
        RecipeManager recipes = new RecipeManager(ParityData.lookup);
        recipes.finalizeRecipeLoading(FeatureFlags.VANILLA_SET);
        // A stand-in client: its font, a level for the slot display context, a player's book.
        Minecraft mc = alloc(Minecraft.class);
        put(mc, Minecraft.class, "font", ParityFont.create(ParityFont.resources()));
        var level = alloc(ClientLevel.class);
        put(level, Level.class, "registryAccess", ParityData.access);
        put(level, ClientLevel.class, "clientLevelData", new ClientLevel.ClientLevelData(net.minecraft.world.Difficulty.NORMAL, false, false));
        put(mc, Minecraft.class, "level", level);
        put(mc, Minecraft.class, "options", new net.minecraft.client.Options(mc, Files.createTempDirectory("opts").toFile()));
        var player = alloc(LocalPlayer.class);
        put(player, LocalPlayer.class, "recipeBook", new ClientRecipeBook());
        put(mc, Minecraft.class, "player", player);
        put(mc, Minecraft.class, "lastInputType", net.minecraft.client.InputType.MOUSE);
        put(mc, Minecraft.class, "textInputManager", new NoTextInput());
        field(Minecraft.class, "instance").set(null, mc);
        var gson = new Gson();
        var out = new StringBuilder();
        for (String line : Files.readAllLines(Path.of(args[0]))) {
            if (line.isBlank()) continue;
            var c = JsonParser.parseString(line).getAsJsonObject();
            var result = new JsonObject();
            try {
                result.add("draws", run(c, mc, recipes));
            } catch (Throwable error) {
                var cause = error instanceof InvocationTargetException && error.getCause() != null ? error.getCause() : error;
                var sw = new java.io.StringWriter();
                cause.printStackTrace(new java.io.PrintWriter(sw));
                result.addProperty("error", sw.toString().lines().limit(8).reduce("", (a, b) -> a + b + " | "));
            }
            out.append(gson.toJson(result)).append('\n');
        }
        Files.writeString(Path.of(args[1]), out.toString(), StandardCharsets.UTF_8);
    }
}
