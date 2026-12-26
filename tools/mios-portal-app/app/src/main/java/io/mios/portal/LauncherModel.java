package io.mios.portal;

import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/**
 * Pure-Java state, ranking, seeding, and persistence helpers for the MiOS Glass Homescreen.
 * Zero Android framework dependencies so every rule is verified by {@code LauncherModelTest}.
 */
public final class LauncherModel {

    public static final String PORTAL_PACKAGE = "io.mios.portal";
    public static final String PORTAL_MAIN_CLASS = "io.mios.portal.MainActivity";
    static final String PORTAL_BROWSER_ALIAS = PORTAL_PACKAGE + ".PortalBrowserLauncher";
    public static final String PORTAL_COMPONENT = PORTAL_PACKAGE + "/" + PORTAL_MAIN_CLASS;
    public static final String LAUNCHER_CLASS = "io.mios.portal.HomeLauncherActivity";
    public static final String LAUNCHER_COMPONENT = PORTAL_PACKAGE + "/" + LAUNCHER_CLASS;

    public static final String TERMINAL_PACKAGE = "com.android.virtualization.terminal";
    public static final String TAILSCALE_PACKAGE = "com.tailscale.ipn";
    public static final String SETTINGS_PACKAGE = "com.android.settings";

    public static final int MAX_HOME_PINNED = 12;
    public static final int MAX_DOCK_PINNED = 4;
    public static final int DEFAULT_HOME_SEED_COUNT = 8;

    public static final String[] DOCK_SEED_PACKAGES = {
            "com.android.dialer",
            "com.google.android.dialer",
            "com.android.messaging",
            "com.google.android.apps.messaging",
            "app.grapheneos.camera",
            "com.android.camera2",
            "com.google.android.GoogleCamera",
            TERMINAL_PACKAGE,
            TAILSCALE_PACKAGE,
            SETTINGS_PACKAGE
    };

    public static final String[] HOME_SEED_PACKAGES = {
            "com.android.dialer",
            "com.google.android.dialer",
            "com.android.messaging",
            "com.google.android.apps.messaging",
            "app.grapheneos.camera",
            "com.android.camera2",
            "com.google.android.GoogleCamera",
            TERMINAL_PACKAGE,
            TAILSCALE_PACKAGE,
            SETTINGS_PACKAGE,
            "com.android.contacts",
            "com.google.android.contacts",
            "com.android.deskclock",
            "com.google.android.deskclock",
            "com.android.calculator2",
            "com.google.android.calculator",
            "com.android.documentsui",
            "com.android.gallery3d"
    };

    public enum FilterMode {
        ALL,
        PINNED,
        MIOS_AND_SYSTEM
    }

    public enum PinResult {
        ADDED,
        REMOVED,
        LIMIT_REACHED,
        INVALID
    }

    private LauncherModel() {
    }

    public static boolean usesDesktopDock(boolean seeded, List<String> saved, List<LauncherAppEntry> catalog) {
        // Older builds persisted their default as regular pins. Do not rewrite the list;
        // only recognize the exact legacy seed, and keep every other custom ordering.
        return !seeded || saved.equals(seedDockPins(catalog, MAX_DOCK_PINNED));
    }

    enum DesktopDockAction { TERMINAL, PORTAL, AI, FILES, SOFTWARE }

    static Set<DesktopDockAction> desktopDockActions(String[] desktopPins) {
        Set<DesktopDockAction> actions = new LinkedHashSet<>();
        for (String id : desktopPins) {
            switch (id) {
                case "mios-terminal": actions.add(DesktopDockAction.TERMINAL); break;
                case "mios-portal": actions.add(DesktopDockAction.PORTAL); break;
                case "mios-ai": actions.add(DesktopDockAction.AI); break;
                case "org.gnome.Nautilus.Devel":
                case "org.gnome.Nautilus": actions.add(DesktopDockAction.FILES); break;
                case "org.gnome.Software": actions.add(DesktopDockAction.SOFTWARE); break;
                default: break; // No Android equivalent registered.
            }
        }
        return actions;
    }

    static float statusIslandRadius(float rounding, int visualHeight) {
        return Math.min(rounding, Math.max(0, visualHeight) / 2f);
    }

    static int statusIslandWidth(int available, int cutoutGap, int padding, int leading, int trailing) {
        int chrome = cutoutGap + padding;
        int half = Math.min(Math.max(0, available - chrome) / 2, Math.max(leading, trailing));
        return Math.min(available, chrome + 2 * half);
    }

    static int dockGap(int width, int count, int preferredGap, int touchTarget) {
        if (count <= 1) return 0;
        return Math.min(preferredGap, Math.max(0, (width - count * touchTarget) / (count - 1)));
    }

    static int dockTileWidth(int width, int count, int preferredTile, int gap) {
        if (count <= 0) return 0;
        return Math.max(1, Math.min(preferredTile, (width - (count - 1) * gap) / count));
    }

    /** Return 4 columns in portrait, 6 columns in landscape. */
    public static int gridColumnsForOrientation(boolean isLandscape) {
        return isLandscape ? 6 : 4;
    }

    /** Returns true for MiOS companion apps and OS system tools. */
    public static boolean isMiosPackage(String packageName) {
        if (packageName == null) return false;
        return PORTAL_PACKAGE.equals(packageName)
                || TERMINAL_PACKAGE.equals(packageName)
                || TAILSCALE_PACKAGE.equals(packageName)
                || SETTINGS_PACKAGE.equals(packageName);
    }

    /**
     * Detects an explicit direct {@code https://} URL typed into the launcher search bar.
     * Rejects cleartext {@code http://}, unsafe schemes, spaces, and plain app search terms.
     */
    public static String detectDirectHttpsUrl(String raw) {
        if (raw == null) return null;
        String trimmed = raw.trim();
        if (trimmed.length() < 10) return null;
        if (!trimmed.regionMatches(true, 0, "https://", 0, 8)) {
            return null;
        }
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(trimmed, null);
        return ev.isAllowed() ? ev.normalizedUrl : null;
    }

    /**
     * Filter and rank app entries by category chip and query (exact > prefix > word-prefix > substring > package).
     */
    public static List<LauncherAppEntry> filterAndRank(
            List<LauncherAppEntry> catalog,
            String query,
            FilterMode mode,
            Set<String> pinnedHome) {
        if (catalog == null || catalog.isEmpty()) {
            return Collections.emptyList();
        }
        String normQuery = query == null ? "" : query.trim().toLowerCase(Locale.ROOT);
        FilterMode effectiveMode = mode == null ? FilterMode.ALL : mode;
        Set<String> pins = pinnedHome == null ? Collections.emptySet() : pinnedHome;

        List<ScoredEntry> scored = new ArrayList<>();
        for (LauncherAppEntry entry : catalog) {
            if (entry == null) continue;
            if (effectiveMode == FilterMode.PINNED && !pins.contains(entry.componentKey)) {
                continue;
            }
            if (effectiveMode == FilterMode.MIOS_AND_SYSTEM && !entry.isSystemOrMios) {
                continue;
            }
            int rank = entry.matchRank(normQuery);
            if (rank < 0) {
                continue;
            }
            scored.add(new ScoredEntry(entry, rank));
        }

        scored.sort(Comparator
                .comparingInt((ScoredEntry s) -> s.rank)
                .thenComparing(s -> s.entry.lowerLabel)
                .thenComparing(s -> s.entry.lowerPackage));

        List<LauncherAppEntry> out = new ArrayList<>(scored.size());
        for (ScoredEntry s : scored) {
            out.add(s.entry);
        }
        return out;
    }

    /**
     * Auto-seed pinned dock apps (max 4), choosing at most one app per family slot
     * (e.g., never pinning two dialers if both AOSP and Google dialer exist).
     */
    public static List<String> seedDockPins(List<LauncherAppEntry> catalog, int maxDock) {
        int limit = Math.max(0, Math.min(MAX_DOCK_PINNED, maxDock));
        if (catalog == null || catalog.isEmpty() || limit == 0) {
            return new ArrayList<>();
        }
        List<String> out = new ArrayList<>();
        Set<String> usedFamilies = new LinkedHashSet<>();
        for (String pkg : DOCK_SEED_PACKAGES) {
            if (out.size() >= limit) break;
            String family = seedFamily(pkg);
            if (usedFamilies.contains(family)) continue;
            LauncherAppEntry match = findFirstByPackage(catalog, pkg);
            if (match != null && !out.contains(match.componentKey)) {
                out.add(match.componentKey);
                usedFamilies.add(family);
            }
        }
        if (out.size() < limit) {
            for (LauncherAppEntry entry : sortedByLabel(catalog)) {
                if (out.size() >= limit) break;
                if (entry.isSynthetic || LAUNCHER_COMPONENT.equals(entry.componentKey)) continue;
                if (!out.contains(entry.componentKey)) {
                    out.add(entry.componentKey);
                }
            }
        }
        return out;
    }

    /** Auto-seed pinned Home favorites (up to {@code maxPins}, deduplicated by componentKey). */
    public static List<String> seedHomePins(List<LauncherAppEntry> catalog, int maxPins) {
        int limit = Math.max(0, Math.min(MAX_HOME_PINNED, maxPins));
        if (catalog == null || catalog.isEmpty() || limit == 0) {
            return new ArrayList<>();
        }
        List<String> out = new ArrayList<>();
        Set<String> usedFamilies = new LinkedHashSet<>();
        for (String pkg : HOME_SEED_PACKAGES) {
            if (out.size() >= limit) break;
            String family = seedFamily(pkg);
            if (usedFamilies.contains(family)) continue;
            LauncherAppEntry match = findFirstByPackage(catalog, pkg);
            if (match != null && !out.contains(match.componentKey)) {
                out.add(match.componentKey);
                usedFamilies.add(family);
            }
        }
        for (LauncherAppEntry entry : sortedByLabel(catalog)) {
            if (out.size() >= limit) break;
            if (entry.isSynthetic || LAUNCHER_COMPONENT.equals(entry.componentKey)) continue;
            if (!out.contains(entry.componentKey)) {
                out.add(entry.componentKey);
            }
        }
        return out;
    }

    /** Resolve persisted component keys against the live installed catalog, preserving order. */
    public static List<LauncherAppEntry> resolveEntries(List<String> keys, List<LauncherAppEntry> catalog) {
        List<LauncherAppEntry> out = new ArrayList<>();
        if (keys == null || catalog == null) return out;
        for (String key : keys) {
            if (key == null || key.isEmpty()) continue;
            for (LauncherAppEntry entry : catalog) {
                if (entry.componentKey.equals(key) && !out.contains(entry)) {
                    out.add(entry);
                    break;
                }
            }
        }
        return out;
    }

    /** Toggle membership in a pin list while enforcing {@code maxSize}. */
    public static PinResult togglePin(List<String> mutablePins, String componentKey, int maxSize) {
        if (mutablePins == null || componentKey == null || componentKey.trim().isEmpty()) {
            return PinResult.INVALID;
        }
        if (mutablePins.contains(componentKey)) {
            mutablePins.remove(componentKey);
            return PinResult.REMOVED;
        }
        if (mutablePins.size() >= maxSize) {
            return PinResult.LIMIT_REACHED;
        }
        mutablePins.add(componentKey);
        return PinResult.ADDED;
    }

    /** Serialize component keys into a safe newline-delimited string (zero JSON deps). */
    public static String serializeKeys(List<String> keys) {
        if (keys == null || keys.isEmpty()) return "";
        StringBuilder sb = new StringBuilder();
        for (String key : keys) {
            if (key == null) continue;
            String clean = key.trim();
            if (clean.isEmpty() || clean.indexOf('\n') >= 0 || clean.indexOf('\r') >= 0) continue;
            if (!clean.contains("/")) continue;
            if (sb.length() > 0) sb.append('\n');
            sb.append(clean);
        }
        return sb.toString();
    }

    /** Deserialize component keys, dropping malformed/duplicate entries safely. */
    public static List<String> deserializeKeys(String raw, int maxItems) {
        List<String> out = new ArrayList<>();
        if (raw == null || raw.isEmpty() || maxItems <= 0) return out;
        for (String line : raw.split("\n")) {
            String clean = line.trim();
            if (clean.isEmpty() || !clean.contains("/")) continue;
            if (!out.contains(clean)) {
                out.add(clean);
                if (out.size() >= maxItems) break;
            }
        }
        return out;
    }

    private static LauncherAppEntry findFirstByPackage(List<LauncherAppEntry> catalog, String pkg) {
        for (LauncherAppEntry entry : catalog) {
            if (entry != null && pkg.equals(entry.packageName)
                    && !LAUNCHER_COMPONENT.equals(entry.componentKey)) {
                return entry;
            }
        }
        return null;
    }

    private static List<LauncherAppEntry> sortedByLabel(List<LauncherAppEntry> catalog) {
        List<LauncherAppEntry> copy = new ArrayList<>(catalog);
        copy.sort(Comparator
                .comparing((LauncherAppEntry e) -> e.lowerLabel)
                .thenComparing(e -> e.lowerPackage));
        return copy;
    }

    private static String seedFamily(String pkg) {
        if (pkg.contains("dialer")) return "phone";
        if (pkg.contains("messaging")) return "messages";
        if (pkg.contains("camera") || pkg.contains("GoogleCamera")) return "camera";
        if (pkg.contains("contacts")) return "contacts";
        if (pkg.contains("deskclock")) return "clock";
        if (pkg.contains("calculator")) return "calc";
        return pkg;
    }

    private static final class ScoredEntry {
        final LauncherAppEntry entry;
        final int rank;

        ScoredEntry(LauncherAppEntry entry, int rank) {
            this.entry = entry;
            this.rank = rank;
        }
    }
}
