package io.mios.portal;

import android.content.Context;
import android.content.SharedPreferences;

import java.util.ArrayList;
import java.util.List;

/**
 * Local preference storage for user-configured Portal HTTPS home URL and appearance mode.
 * Stores NO credentials, NO session tokens, and NO auth headers.
 */
public final class PortalPreferences {

    public enum ThemeMode {
        SYSTEM,
        LIGHT,
        DARK
    }

    private static final String PREFS = "mios_portal_prefs";
    private static final String KEY_PORTAL_URL = "portal_home_url";
    private static final String KEY_THEME_MODE = "theme_mode";
    private static final String KEY_REDUCED_TRANSPARENCY = "reduced_transparency";
    private static final String KEY_BOOKMARKS = "portal_bookmarks";
    private static final String KEY_HISTORY = "portal_history";
    private static final int MAX_BOOKMARKS = 24;
    private static final int MAX_HISTORY = 24;

    private final SharedPreferences prefs;
    private final String defaultPortalUrl;

    public PortalPreferences(Context context) {
        this.prefs = context.getApplicationContext().getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        this.defaultPortalUrl = context.getString(R.string.portal_url);
    }

    public String getPortalHomeUrl() {
        String stored = prefs.getString(KEY_PORTAL_URL, defaultPortalUrl);
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(stored, null);
        return ev.isAllowed() ? ev.normalizedUrl : defaultPortalUrl;
    }

    /** Persist a new Portal home URL only if it passes strict HTTPS validation. */
    public boolean setPortalHomeUrl(String rawInput) {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluateUserInput(rawInput, null);
        if (!ev.isAllowed()) {
            return false;
        }
        prefs.edit().putString(KEY_PORTAL_URL, ev.normalizedUrl).apply();
        return true;
    }

    public PortalUriPolicy.Origin getPortalOrigin() {
        return PortalUriPolicy.parsePortalOrigin(getPortalHomeUrl());
    }

    public ThemeMode getThemeMode() {
        String raw = prefs.getString(KEY_THEME_MODE, ThemeMode.SYSTEM.name());
        try {
            return ThemeMode.valueOf(raw);
        } catch (IllegalArgumentException ignored) {
            return ThemeMode.SYSTEM;
        }
    }

    public void setThemeMode(ThemeMode mode) {
        prefs.edit().putString(KEY_THEME_MODE, (mode == null ? ThemeMode.SYSTEM : mode).name()).apply();
    }

    public boolean isReducedTransparency() {
        return prefs.getBoolean(KEY_REDUCED_TRANSPARENCY, false);
    }

    public void setReducedTransparency(boolean reduced) {
        prefs.edit().putBoolean(KEY_REDUCED_TRANSPARENCY, reduced).apply();
    }

    public List<String> getBookmarks() {
        String raw = prefs.getString(KEY_BOOKMARKS, "");
        List<String> out = new ArrayList<>();
        if (raw == null || raw.isEmpty()) return out;
        for (String line : raw.split("\n")) {
            PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(line, null);
            if (ev.isAllowed() && !out.contains(ev.normalizedUrl)) {
                out.add(ev.normalizedUrl);
            }
        }
        return out;
    }

    public boolean isBookmarked(String rawUrl) {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(rawUrl, null);
        return ev.isAllowed() && getBookmarks().contains(ev.normalizedUrl);
    }

    public boolean toggleBookmark(String rawUrl) {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(rawUrl, null);
        if (!ev.isAllowed()) return false;
        List<String> list = getBookmarks();
        boolean added;
        if (list.contains(ev.normalizedUrl)) {
            list.remove(ev.normalizedUrl);
            added = false;
        } else {
            while (list.size() >= MAX_BOOKMARKS) {
                list.remove(list.size() - 1);
            }
            list.add(0, ev.normalizedUrl);
            added = true;
        }
        prefs.edit().putString(KEY_BOOKMARKS, String.join("\n", list)).apply();
        return added;
    }

    public void clearBookmarks() {
        prefs.edit().remove(KEY_BOOKMARKS).apply();
    }

    public List<String> getHistory() {
        String raw = prefs.getString(KEY_HISTORY, "");
        List<String> out = new ArrayList<>();
        if (raw == null || raw.isEmpty()) return out;
        for (String line : raw.split("\n")) {
            PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(line, null);
            if (ev.isAllowed() && !out.contains(ev.normalizedUrl)) {
                out.add(ev.normalizedUrl);
            }
        }
        return out;
    }

    public void recordHistory(String rawUrl) {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(rawUrl, null);
        if (!ev.isAllowed()) return;
        List<String> list = getHistory();
        list.remove(ev.normalizedUrl);
        list.add(0, ev.normalizedUrl);
        while (list.size() > MAX_HISTORY) {
            list.remove(list.size() - 1);
        }
        prefs.edit().putString(KEY_HISTORY, String.join("\n", list)).apply();
    }

    public void clearHistory() {
        prefs.edit().remove(KEY_HISTORY).apply();
    }
}
