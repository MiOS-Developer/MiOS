package io.mios.portal;

import android.view.KeyEvent;
import org.junit.Test;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

/**
 * Pure-JVM SSOT parity and modifier-contract tests for {@link MiOSKeyboardView}
 * against {@code usr/share/mios/quickshell/KeyboardLayout.qml} and
 * {@link MiOSKeyboardService}.
 */
public class MiOSKeyboardViewTest {

    private static Path resolveRepoRoot() {
        Path p = Paths.get("").toAbsolutePath();
        for (int i = 0; i < 6 && p != null; i++) {
            if (Files.isRegularFile(p.resolve("usr/share/mios/quickshell/KeyboardLayout.qml"))) {
                return p;
            }
            p = p.getParent();
        }
        throw new IllegalStateException("Could not locate repo root from " + Paths.get("").toAbsolutePath());
    }

    private static String readUtf8(Path path) throws IOException {
        return new String(Files.readAllBytes(path), StandardCharsets.UTF_8);
    }

    private static List<String> parseJavaStringArray(String src, String fieldName) {
        Matcher m = Pattern.compile("String\\[\\]\\s+" + Pattern.quote(fieldName) + "\\s*=\\s*\\{(.*?)\\};", Pattern.DOTALL)
                .matcher(src);
        assertTrue("Missing array " + fieldName, m.find());
        return parseQuotedStrings(m.group(1));
    }

    private static List<String[]> parseJavaPairArray(String src, String fieldName) {
        Matcher m = Pattern.compile("String\\[\\]\\[\\]\\s+" + Pattern.quote(fieldName) + "\\s*=\\s*\\{(.*?)\\};", Pattern.DOTALL)
                .matcher(src);
        assertTrue("Missing 2D array " + fieldName, m.find());
        List<String[]> pairs = new ArrayList<>();
        Matcher pm = Pattern.compile("\\{([^}]*)\\}").matcher(m.group(1));
        while (pm.find()) {
            List<String> elems = parseQuotedStrings(pm.group(1));
            assertEquals("Expected pair in " + fieldName, 2, elems.size());
            pairs.add(new String[]{elems.get(0), elems.get(1)});
        }
        return pairs;
    }

    private static List<String> parseQuotedStrings(String body) {
        List<String> out = new ArrayList<>();
        Matcher q = Pattern.compile("\"((?:\\\\.|[^\"\\\\])*)\"").matcher(body);
        while (q.find()) {
            out.add(unescapeJava(q.group(1)));
        }
        return out;
    }

    private static String unescapeJava(String s) {
        StringBuilder sb = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\' && i + 1 < s.length()) {
                char n = s.charAt(++i);
                switch (n) {
                    case '\\': sb.append('\\'); break;
                    case '"': sb.append('"'); break;
                    case '\'': sb.append('\''); break;
                    case 'n': sb.append('\n'); break;
                    case 't': sb.append('\t'); break;
                    case 'u':
                        sb.append((char) Integer.parseInt(s.substring(i + 1, i + 5), 16));
                        i += 4;
                        break;
                    default: sb.append(n); break;
                }
            } else {
                sb.append(c);
            }
        }
        return sb.toString();
    }

    private static List<String> parseQmlModelArray(String qml, String anchorRegex) {
        Matcher m = Pattern.compile(anchorRegex, Pattern.DOTALL).matcher(qml);
        assertTrue("Missing QML model for regex: " + anchorRegex, m.find());
        return parseQuotedStrings(m.group(1));
    }

    private static float parseQmlFlex(String qml, String key) {
        Matcher m = Pattern.compile("key:\\s*\"" + Pattern.quote(key) + "\"[^}]*?flex:\\s*(?:keyboardRoot\\.compact\\s*\\?\\s*)?([0-9.]+)")
                .matcher(qml);
        assertTrue("Missing flex weight for QML key " + key, m.find());
        return Float.parseFloat(m.group(1));
    }

    @Test
    public void letterSymbolAndNumberRowsMatchKeyboardLayoutQmlCompact() throws IOException {
        Path root = resolveRepoRoot();
        String java = readUtf8(root.resolve("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardView.java"));
        String qml = readUtf8(root.resolve("usr/share/mios/quickshell/KeyboardLayout.qml"));

        List<String> l1 = parseJavaStringArray(java, "LETTERS_1");
        List<String> l2 = parseJavaStringArray(java, "LETTERS_2");
        List<String> l3 = parseJavaStringArray(java, "LETTERS_3");
        List<String> s1 = parseJavaStringArray(java, "SYMBOLS_1");
        List<String> s2 = parseJavaStringArray(java, "SYMBOLS_2");
        List<String> s3 = parseJavaStringArray(java, "SYMBOLS_3");

        assertEquals(parseQmlModelArray(qml, "Row 2:.*?\\?\\s*\\[[^]]*\\]\\s*:\\s*\\[(.*?)\\]"), l1);
        assertEquals(parseQmlModelArray(qml, "Row 2:.*?symbolsActive\\s*\\?\\s*\\[(.*?)\\]"), s1);
        assertEquals(parseQmlModelArray(qml, "Caps_Lock.*?model:\\s*keyboardRoot\\.symbolsActive\\s*\\?.*?\\)\\s*:\\s*\\[(.*?)\\]"), l2);
        assertEquals(parseQmlModelArray(qml, "Caps_Lock.*?\\(keyboardRoot\\.compact\\s*\\?\\s*\\[(.*?)\\]\\s*:\\s*\\[\"~\","), s2);
        assertEquals(parseQmlModelArray(qml, "Shift_L.*?model:\\s*keyboardRoot\\.symbolsActive\\s*\\?\\s*\\(keyboardRoot\\.compact\\s*\\?[^)]*\\)\\s*:\\s*\\[(.*?)\\]"), l3);
        assertEquals(parseQmlModelArray(qml, "Shift_L.*?\\(keyboardRoot\\.compact\\s*\\?\\s*\\[(.*?)\\]\\s*:\\s*\\[\":\","), s3);

        List<String[]> numbers = parseJavaPairArray(java, "NUMBER_ROW");
        assertEquals(10, numbers.size());
        for (int i = 0; i < 10; i++) {
            String digit = String.valueOf((i + 1) % 10);
            assertEquals(digit, numbers.get(i)[0]);
            Matcher qm = Pattern.compile("\\{t:\\s*\"" + digit + "\",\\s*s:\\s*\"([^\"]+)\"").matcher(qml);
            assertTrue("Missing digit " + digit + " in KeyboardLayout.qml", qm.find());
            assertEquals(qm.group(1), numbers.get(i)[1]);
        }

        // Compact layout keeps every printable ASCII character (33..126) reachable with zero duplicate keys on ?123 row.
        assertFalse(java.contains("SYMBOL_NUMBER_ROW"));
        Set<String> printable = new LinkedHashSet<>();
        for (String[] p : numbers) {
            printable.add(p[0]);
            printable.add(p[1]);
        }
        for (List<String> row : Arrays.asList(l1, l2, l3)) {
            for (String ch : row) {
                printable.add(ch);
                printable.add(ch.toUpperCase());
            }
        }
        for (List<String> row : Arrays.asList(s1, s2, s3)) {
            printable.addAll(row);
        }
        printable.addAll(Arrays.asList("/", "|", "-", ",", "."));
        for (int cp = 33; cp <= 126; cp++) {
            String ch = String.valueOf((char) cp);
            assertTrue("Missing printable ASCII key '" + ch + "'", printable.contains(ch));
        }
    }

    @Test
    public void compactRow0Row4AndRow5KeysAndFlexMatchKeyboardLayoutQml() throws IOException {
        Path root = resolveRepoRoot();
        String java = readUtf8(root.resolve("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardView.java"));
        String qml = readUtf8(root.resolve("usr/share/mios/quickshell/KeyboardLayout.qml"));

        String[][] expectedR0 = {
                {"Esc", "Escape", "1.18"},
                {"Tab", "Tab", "1.16"},
                {"Ctrl", "Control_L", "1.4"},
                {"Alt", "Alt_L", "1.14"},
                {"Super", "Super_L", "1.65"},
                {"\\u2190", "Left", "0.9"},
                {"\\u2191", "Up", "0.9"},
                {"\\u2193", "Down", "0.9"},
                {"\\u2192", "Right", "0.9"},
        };
        for (String[] spec : expectedR0) {
            assertTrue("Missing R0 key " + spec[1],
                    java.contains("new Key(\"" + spec[0] + "\", \"" + spec[1] + "\", " + spec[2] + "f, true)"));
            assertEquals("Flex mismatch for " + spec[1],
                    Float.parseFloat(spec[2]), parseQmlFlex(qml, spec[1]), 0.001f);
        }

        // Row 4 Shift/Backspace and Row 5 ?123/ABC, / | -, Space, , ., Return.
        assertTrue(java.contains("new Key(caps ? \"\\u21EA\" : \"\\u21E7\", \"Shift_L\", 1.6f, true)"));
        assertTrue(java.contains("new Key(\"\\u232B\", \"BackSpace\", 1.6f, true)"));
        assertEquals(1.6f, parseQmlFlex(qml, "Shift_L"), 0.001f);
        Matcher bsFlex = Pattern.compile("visible:\\s*keyboardRoot\\.compact\\s*\\n\\s*text:\\s*\"\u232B\";\\s*key:\\s*\"BackSpace\";\\s*flex:\\s*([0-9.]+)").matcher(qml);
        assertTrue("Missing compact BackSpace flex", bsFlex.find());
        assertEquals(1.6f, Float.parseFloat(bsFlex.group(1)), 0.001f);

        assertTrue(java.contains("new Key(symbols ? \"ABC\" : \"?123\", \"symbols_toggle\", 1.5f, true)"));
        assertTrue(qml.contains("text: keyboardRoot.symbolsActive ? \"ABC\" : \"?123\""));
        assertEquals(1.5f, parseQmlFlex(qml, "symbols_toggle"), 0.001f);

        for (String sym : Arrays.asList("/", "|", "-", ",", ".")) {
            assertTrue("Missing bottom-row key " + sym,
                    java.contains("new Key(\"" + sym + "\", \"" + sym + "\", 1f, false)"));
        }
        assertTrue(java.contains("new Key(\"MiOS\", \"space\", 2.9f, false)"));
        assertEquals(2.9f, parseQmlFlex(qml, "space"), 0.001f);
        assertTrue(java.contains("new Key(\"\\u23CE\", \"Return\", 1.6f, true)"));
        assertEquals(1.6f, parseQmlFlex(qml, "Return"), 0.001f);
    }

    @Test
    public void stickyModifierMasksAndOneShotReleaseContract() throws IOException {
        Path root = resolveRepoRoot();
        String java = readUtf8(root.resolve("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardView.java"));
        String svc = readUtf8(root.resolve("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardService.java"));

        int ctrlMask = KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON;
        int altMask = KeyEvent.META_ALT_ON | KeyEvent.META_ALT_LEFT_ON;
        int metaMask = KeyEvent.META_META_ON | KeyEvent.META_META_LEFT_ON;
        int shiftMask = KeyEvent.META_SHIFT_ON | KeyEvent.META_SHIFT_LEFT_ON;
        assertTrue(ctrlMask != 0 && altMask != 0 && metaMask != 0 && shiftMask != 0);
        assertEquals(0, ctrlMask & altMask);
        assertEquals(0, ctrlMask & metaMask);
        assertEquals(0, altMask & metaMask);

        Matcher m = Pattern.compile("int metaState\\(\\)\\s*\\{(.*?)\\}", Pattern.DOTALL).matcher(java);
        assertTrue("Missing metaState()", m.find());
        String body = m.group(1);
        assertTrue(body.contains("if (ctrl) m |= android.view.KeyEvent.META_CTRL_ON | android.view.KeyEvent.META_CTRL_LEFT_ON;"));
        assertTrue(body.contains("if (alt) m |= android.view.KeyEvent.META_ALT_ON | android.view.KeyEvent.META_ALT_LEFT_ON;"));
        assertTrue(body.contains("if (superKey) m |= android.view.KeyEvent.META_META_ON | android.view.KeyEvent.META_META_LEFT_ON;"));
        assertTrue(body.contains("if (shift || caps) m |= android.view.KeyEvent.META_SHIFT_ON | android.view.KeyEvent.META_SHIFT_LEFT_ON;"));

        Matcher rel = Pattern.compile("void releaseOneShotModifiers\\(\\)\\s*\\{(.*?)\\}", Pattern.DOTALL).matcher(java);
        assertTrue("Missing releaseOneShotModifiers()", rel.find());
        String relBody = rel.group(1);
        assertTrue(relBody.contains("shift = false;"));
        assertTrue(relBody.contains("ctrl = false;"));
        assertTrue(relBody.contains("alt = false;"));
        assertTrue(relBody.contains("superKey = false;"));
        assertFalse("Caps lock must stay latched across one-shot release", relBody.contains("caps = false;"));

        // Ctrl/Alt/Super toggle sticky state, and service clears one-shots after special keys too.
        assertTrue(java.contains("case \"Control_L\": ctrl = !ctrl;"));
        assertTrue(java.contains("case \"Alt_L\": alt = !alt;"));
        assertTrue(java.contains("case \"Super_L\": superKey = !superKey;"));
        assertTrue(svc.contains("view.releaseOneShotModifiers();"));
        assertNotNull(svc);
    }

    @Test
    public void doubleTapCapsAndSymbolsLayerToggleContract() throws IOException {
        Path root = resolveRepoRoot();
        String java = readUtf8(root.resolve("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardView.java"));

        // Double-tap Shift within 400ms latches Caps; tapping Shift while Caps is on clears both.
        Matcher shiftCase = Pattern.compile("case \"Shift_L\": \\{(.*?)return;", Pattern.DOTALL).matcher(java);
        assertTrue("Missing Shift_L handler", shiftCase.find());
        String s = shiftCase.group(1);
        assertTrue(s.contains("if (caps) {\n                    caps = false;\n                    shift = false;"));
        assertTrue(s.contains("else if (shift && now - lastShiftTapMs < 400) {\n                    caps = true;\n                    shift = false;"));
        assertTrue(s.contains("else {\n                    shift = !shift;"));
        assertTrue(s.contains("lastShiftTapMs = now;"));

        // ?123 toggles symbols layer, keeps digits/symbols unshifted when symbols layer is active.
        assertTrue(java.contains("case \"symbols_toggle\": symbols = !symbols; rebuild(); return;"));
        assertTrue(java.contains("String t = shift && !symbols ? k[1] : k[0];"));
        assertTrue(java.contains("String t = !symbols && upper() ? c.toUpperCase() : c;"));
        assertTrue(java.contains("rows.add(letterRow(symbols ? SYMBOLS_1 : LETTERS_1));"));
        assertTrue(java.contains("rows.add(letterRow(symbols ? SYMBOLS_2 : LETTERS_2));"));
        assertTrue(java.contains("r4.addAll(letterRow(symbols ? SYMBOLS_3 : LETTERS_3));"));
    }
}
