package io.mios.portal;

import android.content.Context;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.util.TypedValue;

/**
 * Runtime view of ALL SSOT-generated MiOS theme, layout, and desktop-matched hyprglass tokens
 * produced by {@code mios-gen render-android-portal-themes.py} from {@code usr/share/mios/mios.toml}.
 */
public final class MiOSThemeTokens {

    public final boolean isDark;
    public final boolean reducedTransparency;
    public final float density;

    public final int pageBg;
    public final int keyboardBg;
    public final int keyboardPanelPct;
    public final int keyboardSelectionPct;
    public final boolean keyboardAcrylic;
    public final int systemBarBg;
    public final int surfaceTint;
    public final int surfaceSolid;
    public final int surfaceRaised;
    public final int textPrimary;
    public final int textSecondary;
    public final int link;
    public final int accent;
    public final int panel;
    public final int primaryBg;
    public final int primaryFg;
    public final int ok;
    public final int warn;
    public final int error;
    public final int info;
    public final int subtle;
    public final int silver;

    public final int glassFill;
    public final int glassTint;
    public final int glassOutline;
    public final int glassHover;
    public final int glassActive;
    public final int glassScrim;
    public final int glassSpecular;
    public final int glassBevelLight;
    public final int glassBevelShadow;
    public final int glassFresnel;
    public final int glassChromaTop;
    public final int glassChromaBottom;
    public final int glassElevationShadow;
    public final int backdropGlowAccent;
    public final int backdropGlowPanel;
    public final int backdropGlowOk;
    public final int backdropGlowWarm;

    public final float cornerRadiusPx;
    public final float cornerRadiusSmPx;
    public final float portalRadiusPx;
    public final float cornerPower;
    public final float insetPx;
    public final float edgeMarginPx;
    public final float focusWidthPx;
    public final float hairlinePx;
    public final int touchTargetPx;
    public final int fieldHeightPx;
    public final int controlHeightPx;
    public final int rowHeightPx;
    public final int compactHeightPx;
    public final int heroPx;
    public final float shadowYPx;
    public final float shadowBlurPx;
    public final int gapPx;
    public final int dockHeightPx;
    public final int topHeightPx;
    public final int topWidthPx;
    public final int appIconSizePx;
    public final int appTilePx;
    public final int drawerPaneMarginPx;
    public final float panelPinnedGapPx;
    public final int panelMinHeightPx;
    public final int motionMs;
    public final int panelTransitionMs;
    public final int backdropFadePct;
    public final int shellScrimPct;
    public final float inactiveOpacity;
    public final float dimStrength;

    public final int agentGlow0;
    public final int agentGlow1;
    public final int agentGlow2;
    public final boolean agentGlowEnabled;
    public final float agentGlowBloomPx;
    public final int agentGlowPausedAlphaPct;

    public final float fsXsSp;
    public final float fsSmSp;
    public final float fsMdSp;
    public final float fsBaseSp;
    public final float fsLgSp;
    public final float fsBrandSp;
    public final float fsH1Sp;

    // Exact hyprglass + decoration.blur SSOT optical parameters
    public final float edgePass;
    public final float edgePassWidthPx;
    public final float edgeThickness;
    public final float bevelSizePx;
    public final float bevelAngleDeg;
    public final float bevelStrength;
    public final float bevelShadow;
    public final float fresnelStrength;
    public final float specularAngleDeg;
    public final float specularStrength;
    public final float chromaticAberration;
    public final float refractionStrength;
    public final float refractionFlow;
    public final float refractionSpread;
    public final float lensDistortion;
    public final float glassOpacity;
    public final float adaptiveDim;
    public final float tintAlpha;
    public final float blurNoise;
    public final float blurVibrancy;
    public final float blurVibrancyDarkness;
    public final float blurContrast;
    public final float blurBrightness;
    public final float frostSigmaPx;
    public final float saturation;
    public final float brightness;
    public final float contrast;
    public final int fillPct;
    public final int outlinePct;
    public final int drawerFillPct;

    private MiOSThemeTokens(Resources res, boolean reducedTransparency) {
        this.reducedTransparency = reducedTransparency;
        this.density = res.getDisplayMetrics().density;
        this.isDark = res.getBoolean(R.bool.mios_is_dark_theme);

        this.pageBg = res.getColor(R.color.mios_page_bg, null);
        this.keyboardBg = res.getColor(R.color.mios_keyboard_bg, null);
        this.keyboardPanelPct = res.getInteger(R.integer.mios_keyboard_panel_pct);
        this.keyboardSelectionPct = res.getInteger(R.integer.mios_keyboard_selection_pct);
        this.keyboardAcrylic = res.getBoolean(R.bool.mios_keyboard_acrylic);
        this.systemBarBg = res.getColor(R.color.mios_system_bar_bg, null);
        this.surfaceTint = res.getColor(R.color.mios_surface_tint, null);
        this.surfaceSolid = res.getColor(R.color.mios_surface_solid, null);
        this.surfaceRaised = res.getColor(R.color.mios_surface_raised, null);
        this.textPrimary = res.getColor(R.color.mios_text_primary, null);
        this.textSecondary = res.getColor(R.color.mios_text_secondary, null);
        this.link = res.getColor(R.color.mios_link, null);
        this.accent = res.getColor(R.color.mios_accent, null);
        this.panel = res.getColor(R.color.mios_panel, null);
        this.primaryBg = res.getColor(R.color.mios_primary_bg, null);
        this.primaryFg = res.getColor(R.color.mios_primary_fg, null);
        this.ok = res.getColor(R.color.mios_ok, null);
        this.warn = res.getColor(R.color.mios_warn, null);
        this.error = res.getColor(R.color.mios_error, null);
        this.info = res.getColor(R.color.mios_info, null);
        this.subtle = res.getColor(R.color.mios_subtle, null);
        this.silver = res.getColor(R.color.mios_silver, null);

        this.glassFill = res.getColor(R.color.mios_glass_fill, null);
        this.glassTint = res.getColor(R.color.mios_glass_tint, null);
        this.glassOutline = res.getColor(R.color.mios_glass_outline, null);
        this.glassHover = res.getColor(R.color.mios_glass_hover, null);
        this.glassActive = res.getColor(R.color.mios_glass_active, null);
        this.glassScrim = res.getColor(R.color.mios_glass_scrim, null);
        this.glassSpecular = res.getColor(R.color.mios_glass_specular, null);
        this.glassBevelLight = res.getColor(R.color.mios_glass_bevel_light, null);
        this.glassBevelShadow = res.getColor(R.color.mios_glass_bevel_shadow, null);
        this.glassFresnel = res.getColor(R.color.mios_glass_fresnel, null);
        this.glassChromaTop = res.getColor(R.color.mios_glass_chroma_top, null);
        this.glassChromaBottom = res.getColor(R.color.mios_glass_chroma_bottom, null);
        this.glassElevationShadow = res.getColor(R.color.mios_glass_elevation_shadow, null);
        this.backdropGlowAccent = res.getColor(R.color.mios_backdrop_glow_accent, null);
        this.backdropGlowPanel = res.getColor(R.color.mios_backdrop_glow_panel, null);
        this.backdropGlowOk = res.getColor(R.color.mios_backdrop_glow_ok, null);
        this.backdropGlowWarm = res.getColor(R.color.mios_backdrop_glow_warm, null);

        this.cornerRadiusPx = res.getDimension(R.dimen.mios_corner_radius);
        this.cornerRadiusSmPx = res.getDimension(R.dimen.mios_corner_radius_sm);
        this.portalRadiusPx = res.getDimension(R.dimen.mios_portal_radius);
        this.cornerPower = getFloat(res, R.dimen.mios_corner_power);
        this.insetPx = res.getDimension(R.dimen.mios_inset);
        this.edgeMarginPx = res.getDimension(R.dimen.mios_edge_margin);
        this.focusWidthPx = res.getDimension(R.dimen.mios_focus_width);
        this.hairlinePx = Math.max(1f, density);
        this.touchTargetPx = res.getDimensionPixelSize(R.dimen.mios_touch_target);
        this.fieldHeightPx = res.getDimensionPixelSize(R.dimen.mios_field_height);
        this.controlHeightPx = res.getDimensionPixelSize(R.dimen.mios_control_height);
        this.rowHeightPx = res.getDimensionPixelSize(R.dimen.mios_row_height);
        this.compactHeightPx = res.getDimensionPixelSize(R.dimen.mios_compact_height);
        this.heroPx = res.getDimensionPixelSize(R.dimen.mios_hero_size);
        this.shadowYPx = res.getDimension(R.dimen.mios_shadow_y);
        this.shadowBlurPx = res.getDimension(R.dimen.mios_shadow_blur);
        this.gapPx = res.getDimensionPixelSize(R.dimen.mios_gap);
        this.dockHeightPx = res.getDimensionPixelSize(R.dimen.mios_dock_height);
        this.topHeightPx = res.getDimensionPixelSize(R.dimen.mios_top_height);
        this.topWidthPx = res.getDimensionPixelSize(R.dimen.mios_top_width);
        this.appIconSizePx = res.getDimensionPixelSize(R.dimen.mios_app_icon_size);
        this.appTilePx = res.getDimensionPixelSize(R.dimen.mios_app_tile_size);
        this.drawerPaneMarginPx = res.getDimensionPixelSize(R.dimen.mios_drawer_pane_margin);
        this.panelPinnedGapPx = res.getDimension(R.dimen.mios_panel_pinned_gap);
        this.panelMinHeightPx = res.getDimensionPixelSize(R.dimen.mios_panel_min_height);
        this.motionMs = res.getInteger(R.integer.mios_motion_ms);
        this.panelTransitionMs = res.getInteger(R.integer.mios_panel_transition_ms);
        this.backdropFadePct = res.getInteger(R.integer.mios_backdrop_fade_pct);
        this.shellScrimPct = res.getInteger(R.integer.mios_shell_scrim_pct);
        this.inactiveOpacity = getFloat(res, R.dimen.mios_inactive_opacity);
        this.dimStrength = getFloat(res, R.dimen.mios_dim_strength);

        this.agentGlow0 = res.getColor(R.color.mios_agent_glow_0, null);
        this.agentGlow1 = res.getColor(R.color.mios_agent_glow_1, null);
        this.agentGlow2 = res.getColor(R.color.mios_agent_glow_2, null);
        this.agentGlowEnabled = res.getBoolean(R.bool.mios_agent_glow_enabled);
        this.agentGlowBloomPx = res.getDimension(R.dimen.mios_agent_glow_bloom);
        this.agentGlowPausedAlphaPct = res.getInteger(R.integer.mios_agent_glow_paused_alpha_pct);

        this.fsXsSp = spFromDimen(res, R.dimen.mios_fs_xs);
        this.fsSmSp = spFromDimen(res, R.dimen.mios_fs_sm);
        this.fsMdSp = spFromDimen(res, R.dimen.mios_fs_md);
        this.fsBaseSp = spFromDimen(res, R.dimen.mios_fs_base);
        this.fsLgSp = spFromDimen(res, R.dimen.mios_fs_lg);
        this.fsBrandSp = spFromDimen(res, R.dimen.mios_fs_brand);
        this.fsH1Sp = spFromDimen(res, R.dimen.mios_fs_h1);

        this.edgePass = getFloat(res, R.dimen.mios_edge_pass);
        this.edgePassWidthPx = res.getDimension(R.dimen.mios_edge_pass_width);
        this.edgeThickness = getFloat(res, R.dimen.mios_edge_thickness);
        this.bevelSizePx = res.getDimension(R.dimen.mios_bevel_size);
        this.bevelAngleDeg = getFloat(res, R.dimen.mios_bevel_angle_deg);
        this.bevelStrength = getFloat(res, R.dimen.mios_bevel_strength);
        this.bevelShadow = getFloat(res, R.dimen.mios_bevel_shadow);
        this.fresnelStrength = getFloat(res, R.dimen.mios_fresnel_strength);
        this.specularAngleDeg = getFloat(res, R.dimen.mios_specular_angle_deg);
        this.specularStrength = getFloat(res, R.dimen.mios_specular_strength);
        this.chromaticAberration = getFloat(res, R.dimen.mios_chromatic_aberration);
        this.refractionStrength = getFloat(res, R.dimen.mios_refraction_strength);
        this.refractionFlow = getFloat(res, R.dimen.mios_refraction_flow);
        this.refractionSpread = getFloat(res, R.dimen.mios_refraction_spread);
        this.lensDistortion = getFloat(res, R.dimen.mios_lens_distortion);
        this.glassOpacity = getFloat(res, R.dimen.mios_glass_opacity);
        this.adaptiveDim = getFloat(res, R.dimen.mios_adaptive_dim);
        this.tintAlpha = getFloat(res, R.dimen.mios_tint_alpha);
        this.blurNoise = getFloat(res, R.dimen.mios_blur_noise);
        this.blurVibrancy = getFloat(res, R.dimen.mios_blur_vibrancy);
        this.blurVibrancyDarkness = getFloat(res, R.dimen.mios_blur_vibrancy_darkness);
        this.blurContrast = getFloat(res, R.dimen.mios_blur_contrast);
        this.blurBrightness = getFloat(res, R.dimen.mios_blur_brightness);
        this.frostSigmaPx = getFloat(res, R.dimen.mios_glass_frost_sigma);
        this.saturation = getFloat(res, R.dimen.mios_glass_saturation);
        this.brightness = getFloat(res, R.dimen.mios_glass_brightness);
        this.contrast = getFloat(res, R.dimen.mios_glass_contrast);
        this.fillPct = res.getInteger(R.integer.mios_glass_fill_pct);
        this.outlinePct = res.getInteger(R.integer.mios_glass_outline_pct);
        this.drawerFillPct = res.getInteger(R.integer.mios_drawer_fill_pct);
    }

    public static MiOSThemeTokens resolve(Context base, PortalPreferences.ThemeMode mode, boolean reducedTransparency) {
        Context themed = base;
        if (mode == PortalPreferences.ThemeMode.LIGHT || mode == PortalPreferences.ThemeMode.DARK) {
            Configuration cfg = new Configuration(base.getResources().getConfiguration());
            int mask = mode == PortalPreferences.ThemeMode.DARK
                    ? Configuration.UI_MODE_NIGHT_YES
                    : Configuration.UI_MODE_NIGHT_NO;
            cfg.uiMode = (cfg.uiMode & ~Configuration.UI_MODE_NIGHT_MASK) | mask;
            themed = base.createConfigurationContext(cfg);
        }
        return new MiOSThemeTokens(themed.getResources(), reducedTransparency);
    }

    public int dp(float dpValue) {
        return Math.round(dpValue * density);
    }

    public MiOSHyprGlassShader.GlassConfig toGlassConfig() {
        return new MiOSHyprGlassShader.GlassConfig(
                isDark,
                density,
                cornerPower,
                edgeThickness,
                refractionStrength,
                refractionFlow,
                refractionSpread,
                lensDistortion,
                chromaticAberration,
                bevelSizePx,
                bevelAngleDeg,
                bevelStrength,
                bevelShadow,
                fresnelStrength,
                specularAngleDeg,
                specularStrength,
                edgePass,
                edgePassWidthPx,
                frostSigmaPx,
                blurNoise,
                blurVibrancy,
                blurVibrancyDarkness,
                blurContrast,
                blurBrightness,
                saturation,
                brightness,
                contrast,
                adaptiveDim,
                glassOpacity,
                tintAlpha,
                glassTint,
                glassFresnel,
                glassBevelLight);
    }

    private static float getFloat(Resources res, int id) {
        TypedValue tv = new TypedValue();
        res.getValue(id, tv, true);
        return tv.getFloat();
    }

    private static float spFromDimen(Resources res, int id) {
        float scaled = res.getDisplayMetrics().scaledDensity;
        return scaled > 0f ? res.getDimension(id) / scaled : 14f;
    }
}
