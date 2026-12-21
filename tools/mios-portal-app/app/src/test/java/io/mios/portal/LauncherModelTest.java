package io.mios.portal;

import org.junit.Test;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

public class LauncherModelTest {

    private static List<LauncherAppEntry> sampleCatalog() {
        return Arrays.asList(
                new LauncherAppEntry(LauncherModel.PORTAL_PACKAGE, LauncherModel.PORTAL_MAIN_CLASS, "MiOS Portal", true, true),
                new LauncherAppEntry(LauncherModel.TERMINAL_PACKAGE, ".MainActivity", "Terminal", true, false),
                new LauncherAppEntry(LauncherModel.TAILSCALE_PACKAGE, ".MainActivity", "Tailscale", true, false),
                new LauncherAppEntry(LauncherModel.SETTINGS_PACKAGE, ".Settings", "Settings", true, false),
                new LauncherAppEntry("com.android.dialer", ".DialtactsActivity", "Phone", true, false),
                new LauncherAppEntry("com.google.android.dialer", ".Dialer", "Phone Alt", true, false),
                new LauncherAppEntry("com.android.messaging", ".ConversationList", "Messages", true, false),
                new LauncherAppEntry("app.grapheneos.camera", ".CameraActivity", "Camera", true, false),
                new LauncherAppEntry("org.example.notes", ".NotesActivity", "Field Notes", false, false),
                new LauncherAppEntry("org.example.mycam", ".MainActivity", "My Cam Tool", false, false),
                new LauncherAppEntry("org.example.cam", ".MainActivity", "Cam", false, false)
        );
    }

    @Test
    public void statusIslandUsesDesktopBarRadiusAndIntrinsicWidth() {
        assertEquals(14f, LauncherModel.statusIslandRadius(28f, 28), 0.01f);
        assertEquals(10f, LauncherModel.statusIslandRadius(10f, 28), 0.01f);
        assertEquals(222, LauncherModel.statusIslandWidth(484 - 16, 42, 12, 76, 84));
        assertEquals(180, LauncherModel.statusIslandWidth(180, 42, 12, 76, 84));
        assertEquals(40, LauncherModel.statusIslandWidth(40, 42, 12, 76, 84));
    }

    @Test
    public void desktopDockKeepsOrderAndDeduplicatesAliases() {
        String[] desktop = {"org.gnome.Nautilus", "mios-portal", "mios-terminal",
                "unknown", "org.gnome.Nautilus.Devel", "mios-portal", "mios-ai", "org.gnome.Software"};
        assertEquals("[FILES, PORTAL, TERMINAL, AI, SOFTWARE]", LauncherModel.desktopDockActions(desktop).toString());
    }

    @Test
    public void dockUsesDesktopSpacingAndFitsPixelWidth() {
        int count = 6; // default desktop pins + drawer gate
        for (int viewport : new int[]{320, 360, 484, 720}) {
            int available = viewport - 2 * 8 - 4 * 6;
            int gap = LauncherModel.dockGap(available, count, 8, 48);
            int tile = LauncherModel.dockTileWidth(available, count, 48, gap);
            assertTrue(count * tile + (count - 1) * gap <= available);
            assertTrue(tile >= 44);
            if (viewport >= 484) {
                assertEquals(8, gap);
                assertEquals(48, tile);
            }
        }
    }

    @Test
    public void desktopDefaultsReplaceOnlyExactLegacySeed() {
        List<LauncherAppEntry> catalog = sampleCatalog();
        List<String> legacy = LauncherModel.seedDockPins(catalog, LauncherModel.MAX_DOCK_PINNED);
        assertTrue(LauncherModel.usesDesktopDock(false, java.util.Collections.emptyList(), catalog));
        assertTrue(LauncherModel.usesDesktopDock(true, legacy, catalog));
        assertFalse(LauncherModel.usesDesktopDock(true, java.util.Collections.emptyList(), catalog));
        List<String> reordered = new java.util.ArrayList<>(legacy);
        java.util.Collections.reverse(reordered);
        assertFalse(LauncherModel.usesDesktopDock(true, reordered, catalog));
    }

    @Test
    public void filterAndRankPrioritizesExactThenPrefixThenSubstring() {
        List<LauncherAppEntry> ranked = LauncherModel.filterAndRank(
                sampleCatalog(), "cam", LauncherModel.FilterMode.ALL, null);
        assertEquals(3, ranked.size());
        assertEquals("Cam", ranked.get(0).label);
        assertEquals("Camera", ranked.get(1).label);
        assertEquals("My Cam Tool", ranked.get(2).label);
    }

    @Test
    public void filterAndRankRespectsPinnedAndMiosSystemModes() {
        List<LauncherAppEntry> catalog = sampleCatalog();
        Set<String> pins = new HashSet<>(Arrays.asList(
                LauncherAppEntry.makeKey("org.example.notes", ".NotesActivity"),
                LauncherAppEntry.makeKey(LauncherModel.TERMINAL_PACKAGE, ".MainActivity")
        ));

        List<LauncherAppEntry> pinnedOnly = LauncherModel.filterAndRank(
                catalog, "", LauncherModel.FilterMode.PINNED, pins);
        assertEquals(2, pinnedOnly.size());
        assertEquals("Field Notes", pinnedOnly.get(0).label);
        assertEquals("Terminal", pinnedOnly.get(1).label);

        List<LauncherAppEntry> systemOnly = LauncherModel.filterAndRank(
                catalog, "", LauncherModel.FilterMode.MIOS_AND_SYSTEM, pins);
        assertFalse(systemOnly.stream().anyMatch(e -> e.label.equals("Field Notes")));
        assertTrue(systemOnly.stream().anyMatch(e -> e.packageName.equals(LauncherModel.TERMINAL_PACKAGE)));
        assertTrue(systemOnly.stream().anyMatch(e -> e.packageName.equals(LauncherModel.TAILSCALE_PACKAGE)));
    }

    @Test
    public void directHttpsDetectionAcceptsValidHttpsAndRejectsUnsafe() {
        assertEquals("https://portal.example/",
                LauncherModel.detectDirectHttpsUrl("https://portal.example/"));
        assertEquals("https://example.com/path",
                LauncherModel.detectDirectHttpsUrl("  HTTPS://EXAMPLE.COM/path "));

        assertNull(LauncherModel.detectDirectHttpsUrl("http://example.com/"));
        assertNull(LauncherModel.detectDirectHttpsUrl("javascript:alert(1)"));
        assertNull(LauncherModel.detectDirectHttpsUrl("https://user:pass@example.com/"));
        assertNull(LauncherModel.detectDirectHttpsUrl("camera"));
        assertNull(LauncherModel.detectDirectHttpsUrl("https://bad host/"));
        assertNull(LauncherModel.detectDirectHttpsUrl(""));
        assertNull(LauncherModel.detectDirectHttpsUrl(null));
    }

    @Test
    public void gridColumnsMatchOrientation() {
        assertEquals(4, LauncherModel.gridColumnsForOrientation(false));
        assertEquals(6, LauncherModel.gridColumnsForOrientation(true));
    }

    @Test
    public void seedDockPinsDeduplicatesFamiliesAndRespectsLimit() {
        List<String> dock = LauncherModel.seedDockPins(sampleCatalog(), LauncherModel.MAX_DOCK_PINNED);
        assertEquals(4, dock.size());
        assertEquals("com.android.dialer/.DialtactsActivity", dock.get(0));
        assertEquals("com.android.messaging/.ConversationList", dock.get(1));
        assertEquals("app.grapheneos.camera/.CameraActivity", dock.get(2));
        assertEquals(LauncherModel.TERMINAL_PACKAGE + "/.MainActivity", dock.get(3));
        assertFalse("must not seed duplicate dialer family", dock.contains("com.google.android.dialer/.Dialer"));
    }

    @Test
    public void togglePinEnforcesMaxSizeAndUnpinsCleanly() {
        List<String> dock = new ArrayList<>();
        assertEquals(LauncherModel.PinResult.ADDED, LauncherModel.togglePin(dock, "a/.A", 2));
        assertEquals(LauncherModel.PinResult.ADDED, LauncherModel.togglePin(dock, "b/.B", 2));
        assertEquals(LauncherModel.PinResult.LIMIT_REACHED, LauncherModel.togglePin(dock, "c/.C", 2));
        assertEquals(2, dock.size());
        assertEquals(LauncherModel.PinResult.REMOVED, LauncherModel.togglePin(dock, "a/.A", 2));
        assertEquals(LauncherModel.PinResult.ADDED, LauncherModel.togglePin(dock, "c/.C", 2));
        assertEquals(Arrays.asList("b/.B", "c/.C"), dock);
    }

    @Test
    public void serializeAndDeserializeKeysRoundTripAndDropCorrupt() {
        List<String> input = Arrays.asList(
                "com.android.dialer/.DialtactsActivity",
                "malformed-no-slash",
                "com.android.dialer/.DialtactsActivity",
                "com.tailscale.ipn/.MainActivity"
        );
        String raw = LauncherModel.serializeKeys(input);
        assertNotNull(raw);
        List<String> restored = LauncherModel.deserializeKeys(raw + "\nbadline\n", LauncherModel.MAX_HOME_PINNED);
        assertEquals(Arrays.asList(
                "com.android.dialer/.DialtactsActivity",
                "com.tailscale.ipn/.MainActivity"
        ), restored);
    }

    @Test
    public void homeSeedingExcludesLauncherActivityAndSyntheticEntries() {
        List<LauncherAppEntry> catalog = new ArrayList<>(sampleCatalog());
        catalog.add(new LauncherAppEntry(LauncherModel.PORTAL_PACKAGE, LauncherModel.LAUNCHER_CLASS, "MiOS", true, false));
        List<String> home = LauncherModel.seedHomePins(catalog, LauncherModel.DEFAULT_HOME_SEED_COUNT);
        assertEquals(8, home.size());
        assertFalse(home.contains(LauncherModel.LAUNCHER_COMPONENT));
        assertFalse(home.contains(LauncherModel.PORTAL_COMPONENT));
    }
}
