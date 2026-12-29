// Generates and dumps the tables behind crates/sunrise-core/src/java_character.rs and
// crates/sunrise-core/src/java_regex/ from the public java.lang.Character API; no JDK implementation source is read.
//
//   java tools/JavaCharacterTables.java tables   prints LETTER_OR_DIGIT and DIGITS as Rust source
//   java tools/JavaCharacterTables.java dump     prints "unit letterOrDigit [digit for each of 39 radices]" for
//                                                every unit that is a letter or digit (the digits only when
//                                                some radix accepts it), for the daily test
//                                                java_character::tests::matches_java_character
//   java tools/JavaCharacterTables.java spaces   prints "unit isWhitespace isSpaceChar" for every unit that is
//                                                either, for the same test
//   java tools/JavaCharacterTables.java categories   prints java_regex/unicode_tables.rs
//   java tools/JavaCharacterTables.java properties   prints java_regex/property_tables.rs
//
// Tables in the repository were produced by:
//   openjdk version "25.0.5" 2026-10-20 LTS
//   OpenJDK Runtime Environment Temurin-25.0.5+8 (build 25.0.5+8-LTS)
//   OpenJDK 64-Bit Server VM Temurin-25.0.5+8 (build 25.0.5+8-LTS, mixed mode, sharing)
//   runtime: java.vendor "Eclipse Adoptium", java.runtime.version "25.0.5+8-LTS", Unicode 16 (Java 25)

import java.lang.Character.UnicodeBlock;
import java.lang.Character.UnicodeScript;
import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.function.IntFunction;
import java.util.function.IntPredicate;

public final class JavaCharacterTables {
    // Radices a caller can pass: 0 to 37 (both sides of the valid 2..=36) and the largest unsigned 32-bit value.
    static final int[] RADICES = new int[39];

    static {
        for (int radix = 0; radix <= 37; radix++) {
            RADICES[radix] = radix;
        }
        RADICES[38] = -1; // u32::MAX as a Java int
    }

    public static void main(String[] args) throws IllegalAccessException {
        switch (args.length == 1 ? args[0] : "") {
            case "tables" -> tables();
            case "dump" -> dump();
            case "spaces" -> spaces();
            case "categories" -> categories();
            case "properties" -> properties();
            default -> {
                System.err.println("usage: JavaCharacterTables tables|dump|spaces|categories|properties");
                System.exit(2);
            }
        }
    }

    static void tables() {
        System.out.println("const LETTER_OR_DIGIT: &[(u16, u16)] = &[");
        int start = -1;
        for (int unit = 0; unit <= 0x10000; unit++) {
            boolean in = unit <= 0xFFFF && Character.isLetterOrDigit((char) unit);
            if (in && start < 0) {
                start = unit;
            } else if (!in && start >= 0) {
                System.out.printf("    (0x%04X, 0x%04X),%n", start, unit - 1);
                start = -1;
            }
        }
        System.out.println("];");
        System.out.println();
        System.out.println("const DIGITS: &[(u16, u16, u8)] = &[");
        int first = 0;
        int previous = -1;
        for (int unit = 0; unit <= 0x10000; unit++) {
            int value = unit <= 0xFFFF ? Character.digit((char) unit, 36) : -1;
            boolean continues = start >= 0 && value >= 0 && value == previous + 1;
            if (start >= 0 && !continues) {
                System.out.printf("    (0x%04X, 0x%04X, %d),%n", start, unit - 1, first);
                start = -1;
            }
            if (value >= 0 && start < 0) {
                start = unit;
                first = value;
            }
            previous = value;
        }
        System.out.println("];");
    }

    static void dump() {
        for (int unit = 0; unit <= 0xFFFF; unit++) {
            char c = (char) unit;
            boolean letterOrDigit = Character.isLetterOrDigit(c);
            StringBuilder digits = new StringBuilder();
            boolean any = false;
            for (int radix : RADICES) {
                int value = Character.digit(c, radix);
                any |= value >= 0;
                digits.append(' ').append(value);
            }
            if (letterOrDigit || any) {
                System.out.println(unit + " " + letterOrDigit + (any ? digits : ""));
            }
        }
    }

    static void spaces() {
        for (int unit = 0; unit <= 0xFFFF; unit++) {
            char c = (char) unit;
            boolean whitespace = Character.isWhitespace(c);
            boolean spaceChar = Character.isSpaceChar(c);
            if (whitespace || spaceChar) {
                System.out.println(unit + " " + whitespace + " " + spaceChar);
            }
        }
    }

    static final String HEADER = "//! Unicode 16.0 data as Java 25's `Character` reports it.%n"
            + "//! Generated by the `%s` mode of `JavaCharacterTables` in `tools/`; do not edit by hand.%n";

    static void table(String doc, String id, String type, List<String> items) {
        System.out.printf("%n/// %s%n#[rustfmt::skip]%npub(super) const %s: &[%s] = &[%n", doc, id, type);
        StringBuilder line = new StringBuilder("   ");
        for (String item : items) {
            if (line.length() + item.length() + 2 > 118) {
                System.out.println(line);
                line = new StringBuilder("   ");
            }
            line.append(' ').append(item).append(',');
        }
        System.out.println(line);
        System.out.println("];");
    }

    static String hex(int value) {
        return "0x" + Integer.toHexString(value);
    }

    static int category(int cp) {
        return cp <= Character.MAX_CODE_POINT ? Character.getType(cp) : -1;
    }

    static void categories() {
        List<String> runs = new ArrayList<>();
        for (int cp = 0; cp <= Character.MAX_CODE_POINT; ) {
            int first = category(cp);
            int second = category(cp + 1);
            boolean alternates = first != second && (first == 1 || first == 2) && (second == 1 || second == 2);
            int end = cp + 1;
            while (category(end) == (alternates && (end - cp) % 2 == 1 ? second : first)) {
                end++;
            }
            runs.add(hex(cp << 5 | (!alternates ? first : first == 1 ? 31 : 17)));
            cp = end;
        }
        System.out.printf(HEADER, "categories");
        table("`first code point << 5 | category number` runs; 17 alternates Ll, Lu and 31 alternates Lu, Ll.",
                "CATEGORY_RUNS", "u32", runs);
    }

    // Numbers `of`'s answers in the order they first appear and lists where the answer changes.
    static <T> List<String> runs(IntFunction<T> of, Map<T, Integer> numbers) {
        List<String> runs = new ArrayList<>();
        int previous = -1;
        for (int cp = 0; cp <= Character.MAX_CODE_POINT; cp++) {
            T value = of.apply(cp);
            numbers.putIfAbsent(value, numbers.size());
            int number = numbers.get(value);
            if (number != previous) {
                runs.add(hex(cp << 9 | number));
            }
            previous = number;
        }
        return runs;
    }

    static List<String> edges(IntPredicate property) {
        List<String> edges = new ArrayList<>();
        boolean previous = false;
        for (int cp = 0; cp <= Character.MAX_CODE_POINT; cp++) {
            if (property.test(cp) != previous) {
                previous = !previous;
                edges.add(hex(cp));
            }
        }
        return edges;
    }

    static List<String> pairs(Map<String, Integer> names) {
        List<String> pairs = new ArrayList<>();
        names.forEach((name, number) -> pairs.add("(\"" + name + "\", " + number + ")"));
        return pairs;
    }

    static int number(Map<?, Integer> numbers, Object value) {
        @SuppressWarnings("unchecked")
        Map<Object, Integer> any = (Map<Object, Integer>) numbers;
        any.putIfAbsent(value, any.size());
        return any.get(value);
    }

    static Map<String, Integer> scriptNames(Map<UnicodeScript, Integer> numbers) {
        Map<String, Integer> names = new TreeMap<>();
        for (UnicodeScript script : UnicodeScript.values()) {
            names.put(script.name(), number(numbers, script));
        }
        // forName also knows ISO 15924 codes, which no public method lists.
        for (int code = 0; code < 26 * 26 * 26 * 26; code++) {
            char[] letters = new char[4];
            for (int i = 3, rest = code; i >= 0; i--, rest /= 26) {
                letters[i] = (char) ('A' + rest % 26);
            }
            String name = new String(letters);
            try {
                names.put(name, number(numbers, UnicodeScript.forName(name)));
            } catch (IllegalArgumentException unknown) {
                continue;
            }
        }
        return names;
    }

    static Map<String, Integer> blockNames(Map<UnicodeBlock, Integer> numbers) throws IllegalAccessException {
        List<String> spellings = new ArrayList<>(List.of("GREEK AND COPTIC", "CYRILLIC SUPPLEMENT",
                "COMBINING DIACRITICAL MARKS FOR SYMBOLS", "SURROGATES_AREA"));
        for (Field field : UnicodeBlock.class.getFields()) {
            // The deprecated SURROGATES_AREA holds no character and is known by its constant's name only.
            if (field.getType() != UnicodeBlock.class || field.isAnnotationPresent(Deprecated.class)) {
                continue;
            }
            // The constant hides which of its underscores is a space and which a hyphen: ask for each combination.
            String[] words = field.getName().split("_");
            boolean found = false;
            for (int hyphens = 0; hyphens < 1 << (words.length - 1); hyphens++) {
                StringBuilder name = new StringBuilder(words[0]);
                for (int i = 1; i < words.length; i++) {
                    name.append((hyphens >> (i - 1) & 1) == 1 ? '-' : ' ').append(words[i]);
                }
                try {
                    if (UnicodeBlock.forName(name.toString()) == field.get(null)) {
                        spellings.add(name.toString());
                        found = true;
                    }
                } catch (IllegalArgumentException unknown) {
                    continue;
                }
            }
            if (!found) {
                System.err.println("no spelling of block " + field.getName());
                System.exit(1);
            }
        }
        Map<String, Integer> names = new TreeMap<>();
        for (String name : spellings) {
            names.put(name, number(numbers, UnicodeBlock.forName(name)));
        }
        return names;
    }

    static void properties() throws IllegalAccessException {
        Map<UnicodeScript, Integer> scripts = new HashMap<>();
        Map<UnicodeBlock, Integer> blocks = new HashMap<>();
        List<String> scriptRuns = runs(UnicodeScript::of, scripts);
        List<String> blockRuns = runs(UnicodeBlock::of, blocks);
        System.out.printf(HEADER, "properties");
        table("Every script name Java knows, in upper case and sorted, with its number in `SCRIPT_RUNS`.",
                "SCRIPTS", "(&str, u32)", pairs(scriptNames(scripts)));
        table("The block names Java knows, sorted, with their number in `BLOCK_RUNS`; `block_number` derives the "
                + "other spellings.", "BLOCKS", "(&str, u32)", pairs(blockNames(blocks)));
        table("`first code point << 9 | script number` runs, the scripts numbered as they first appear.",
                "SCRIPT_RUNS", "u32", scriptRuns);
        table("`first code point << 9 | block number` runs, the blocks and \"no block\" numbered as they first appear.",
                "BLOCK_RUNS", "u32", blockRuns);
        String doc = "Where `Character.%s` turns true, false, true and so on.";
        table(doc.formatted("isIdeographic"), "IDEOGRAPHIC", "u32", edges(Character::isIdeographic));
        table(doc.formatted("isMirrored"), "MIRRORED", "u32", edges(Character::isMirrored));
        table(doc.formatted("isEmoji"), "EMOJI", "u32", edges(Character::isEmoji));
        table(doc.formatted("isEmojiPresentation"), "EMOJI_PRESENTATION", "u32", edges(Character::isEmojiPresentation));
        table(doc.formatted("isEmojiModifierBase"), "EMOJI_MODIFIER_BASE", "u32", edges(Character::isEmojiModifierBase));
        table(doc.formatted("isEmojiComponent"), "EMOJI_COMPONENT", "u32", edges(Character::isEmojiComponent));
        table(doc.formatted("isExtendedPictographic"), "EXTENDED_PICTOGRAPHIC", "u32",
                edges(Character::isExtendedPictographic));
    }
}
