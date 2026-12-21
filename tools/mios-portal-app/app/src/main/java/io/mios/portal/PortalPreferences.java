package io.mios.portal;

import android.content.Context;
import android.content.SharedPreferences;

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
}
