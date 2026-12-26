package io.mios.portal;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.RadialGradient;
import android.graphics.RenderEffect;
import android.graphics.Shader;
import android.os.Build;
import android.view.View;

/**
 * The MiOS living wallpaper behind the launcher and the Portal chrome.
 *
 * On API 33+ with live mode enabled this draws the GPU port of the desktop living wallpaper
 * ({@link MiOSLivingWallpaper}: the {@code Host.qml} / {@code ocean-sim.frag} / {@code ocean-present.frag}
 * palette emitters, flow and calm-ocean grade) and animates it on the display's frame clock while visible.
 * Older devices, software canvases and {@code reducedTransparency} use the static Canvas aurora below.
 */
public final class MiOSBackdropView extends View {

    /** Wallpaper step interval while animating (the desktop's [theme.wallpaper] reference rate is 30/s). */
    private long frameIntervalMs;

    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private MiOSThemeTokens tokens;
    private float phase = 0f;
    private Object live; // MiOSLivingWallpaper on API 33+
    private boolean animating = false;
    private boolean requireAnimatingForLive;

    public MiOSBackdropView(Context context, MiOSThemeTokens tokens) {
        super(context);
        setWillNotDraw(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        applyTokens(tokens);
    }

    /** Turn the GPU living wallpaper on (API 33+); a no-op elsewhere. */
    public void setLiveEnabled(boolean on) {
        if (on && live == null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            try {
                live = new MiOSLivingWallpaper(tokens == null || tokens.isDark);
            } catch (RuntimeException e) {
                live = null; // AGSL compile failure: keep the static aurora
            }
        } else if (!on && live != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ((MiOSLivingWallpaper) live).release();
            live = null;
        }
        applyTokens(tokens);
    }

    /** HOME must not submit new private renderer work while it lacks foreground focus. */
    public void requireActiveAnimationForLiveWallpaper() {
        requireAnimatingForLive = true;
    }

    private boolean canRenderLive() {
        return isLive() && (!requireAnimatingForLive || animating);
    }

    /** Optional per-host throttle, leaving the existing launcher presentation clock alone. */
    public void setAnimationFrameIntervalMs(long intervalMs) {
        frameIntervalMs = Math.max(0L, intervalMs);
    }

    public boolean isLive() {
        return live != null && tokens != null && !tokens.reducedTransparency;
    }

    /** Animate while the host is resumed and visible; stop to use zero GPU when covered. */
    public void setAnimating(boolean on) {
        if (animating == on) return;
        animating = on;
        if (on || requireAnimatingForLive) postInvalidateOnAnimation();
    }

    public void applyTokens(MiOSThemeTokens tokens) {
        this.tokens = tokens;
        if (tokens == null) return;
        if (live != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ((MiOSLivingWallpaper) live).setDark(tokens.isDark);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (live == null && !tokens.reducedTransparency && tokens.frostSigmaPx > 0.001f) {
                float blurPx = tokens.frostSigmaPx * tokens.density;
                setRenderEffect(RenderEffect.createBlurEffect(blurPx, blurPx, Shader.TileMode.CLAMP));
            } else {
                setRenderEffect(null); // the living wallpaper is presented sharp, as on the desktop
            }
        }
        invalidate();
    }

    public void setPhase(float phase) {
        this.phase = phase;
        if (!isLive()) invalidate();
    }

    /** A GPU-only {@code HARDWARE} snapshot of the current living-wallpaper frame for the glass, or null. */
    public Bitmap renderLiveBackdrop(int bw, int bh) {
        if (!canRenderLive() || Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return null;
        return ((MiOSLivingWallpaper) live).renderHardwareBitmap(bw, bh);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        if (tokens == null) return;
        if (canRenderLive() && canvas.isHardwareAccelerated() && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            MiOSLivingWallpaper wp = (MiOSLivingWallpaper) live;
            boolean drawn;
            boolean trace = frameIntervalMs > 0 || requireAnimatingForLive;
            if (trace) android.os.Trace.beginSection(requireAnimatingForLive
                    ? "MiOS_LauncherWallpaperFrame" : "MiOS_BrowserWallpaper");
            try {
                drawn = wp.draw(canvas, getWidth(), getHeight(), getResources().getDisplayMetrics().density,
                        frameIntervalMs, animating || frameIntervalMs == 0);
            } finally {
                if (trace) android.os.Trace.endSection();
            }
            if (drawn) {
                if (animating && isShown()) scheduleLiveFrame();
                return;
            }
            if (wp.isFailed()) {
                live = null;
                applyTokens(tokens);
            } else if (animating && isShown()) {
                scheduleLiveFrame();
            }
        }
        drawAurora(canvas, tokens, getWidth(), getHeight(), phase, paint);
    }

    private void scheduleLiveFrame() {
        if (frameIntervalMs > 0) postInvalidateDelayed(frameIntervalMs);
        else postInvalidateOnAnimation();
    }

    @Override
    protected void onDetachedFromWindow() {
        super.onDetachedFromWindow();
        if (live != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ((MiOSLivingWallpaper) live).release();
        }
    }

    @Override
    protected void onWindowVisibilityChanged(int visibility) {
        super.onWindowVisibilityChanged(visibility);
        if (visibility == VISIBLE && animating) postInvalidateOnAnimation();
    }

    /** Render the MiOS Aurora wallpaper into a standalone bitmap for Android {@code WallpaperManager}. */
    public static Bitmap renderAuroraBitmap(MiOSThemeTokens tokens, int width, int height) {
        int safeW = Math.max(64, width);
        int safeH = Math.max(64, height);
        Bitmap bmp = Bitmap.createBitmap(safeW, safeH, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(bmp);
        Paint p = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.DITHER_FLAG);
        drawAurora(canvas, tokens, safeW, safeH, 0.25f, p);
        return bmp;
    }

    public static void drawAurora(Canvas canvas, MiOSThemeTokens tokens, int w, int h, float phase, Paint p) {
        if (tokens == null || w <= 0 || h <= 0) return;

        int baseBg = tokens.isDark
                ? MiOSGlassGeometry.compositeOver(0xFF070A12, MiOSGlassGeometry.withAlpha(tokens.pageBg, 0.42f))
                : tokens.pageBg;
        canvas.drawColor(baseBg);
        if (tokens.reducedTransparency) {
            return;
        }

        int washTop = tokens.isDark
                ? MiOSGlassGeometry.withAlpha(tokens.panel, 0.34f)
                : MiOSGlassGeometry.withAlpha(tokens.accent, 0.14f);
        int washMid = tokens.isDark
                ? MiOSGlassGeometry.withAlpha(tokens.info, 0.20f)
                : MiOSGlassGeometry.withAlpha(tokens.info, 0.16f);
        int washBot = tokens.isDark
                ? 0xFF060911
                : MiOSGlassGeometry.withAlpha(tokens.ok, 0.12f);
        p.setShader(new LinearGradient(0, 0, w, h,
                new int[]{washTop, washMid, washBot},
                new float[]{0f, 0.48f, 1f}, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, w, h, p);
        p.setShader(null);

        float maxDim = Math.max(w, h);
        float t = phase * 0.4f;

        float r0x = (float) (-0.08 + 0.05 * Math.sin(t)) * w;
        float r0y = (float) (0.34 + 0.04 * Math.cos(t * 0.9)) * h;
        float r1x = (float) (1.08 + 0.04 * Math.cos(t * 0.8)) * w;
        float r1y = (float) (0.16 + 0.04 * Math.sin(t * 1.1)) * h;
        p.setShader(new LinearGradient(r0x, r0y, r1x, r1y,
                new int[]{
                        0x00000000,
                        MiOSGlassGeometry.withAlpha(tokens.accent, tokens.isDark ? 0.36f : 0.24f),
                        MiOSGlassGeometry.withAlpha(tokens.info, tokens.isDark ? 0.42f : 0.28f),
                        MiOSGlassGeometry.withAlpha(tokens.ok, tokens.isDark ? 0.30f : 0.20f),
                        0x00000000
                },
                new float[]{0f, 0.26f, 0.52f, 0.78f, 1f}, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, w, h, p);
        p.setShader(null);

        float p1x = (float) (0.18 + 0.12 * Math.sin(t)) * w;
        float p1y = (float) (0.14 + 0.07 * Math.cos(t * 1.5)) * h;
        float p2x = (float) (0.86 + 0.08 * Math.cos(t * 1.2)) * w;
        float p2y = (float) (0.28 - 0.08 * Math.sin(t * 0.8)) * h;
        float p3x = (float) (0.78 + 0.10 * Math.sin(t * 0.9)) * w;
        float p3y = (float) (0.76 + 0.08 * Math.cos(t * 1.1)) * h;
        float p4x = (float) (0.14 + 0.09 * Math.cos(t * 0.7)) * w;
        float p4y = (float) (0.88 + 0.05 * Math.sin(t * 1.3)) * h;
        float p5x = (float) (0.50 + 0.07 * Math.sin(t * 1.1)) * w;
        float p5y = (float) (0.50 + 0.06 * Math.cos(t * 0.6)) * h;

        float boost = tokens.isDark ? 0.56f : 0.34f;
        drawGlow(canvas, w, h, p, p1x, p1y, maxDim * 0.46f,
                MiOSGlassGeometry.withAlpha(tokens.accent, boost));
        drawGlow(canvas, w, h, p, p2x, p2y, maxDim * 0.50f,
                MiOSGlassGeometry.withAlpha(tokens.info, boost * 0.92f));
        drawGlow(canvas, w, h, p, p3x, p3y, maxDim * 0.48f,
                MiOSGlassGeometry.withAlpha(tokens.ok, boost * 0.78f));
        drawGlow(canvas, w, h, p, p4x, p4y, maxDim * 0.44f,
                MiOSGlassGeometry.withAlpha(tokens.panel, tokens.isDark ? 0.62f : 0.36f));
        drawGlow(canvas, w, h, p, p5x, p5y, maxDim * 0.36f,
                MiOSGlassGeometry.scaleAlpha(tokens.backdropGlowWarm, tokens.isDark ? 1.85f : 1.35f));

        drawGlow(canvas, w, h, p, w * 0.50f, h * 0.08f, maxDim * 0.28f,
                MiOSGlassGeometry.withAlpha(tokens.accent, tokens.isDark ? 0.30f : 0.18f));
        drawGlow(canvas, w, h, p, w * 0.50f, h * 0.94f, maxDim * 0.34f,
                MiOSGlassGeometry.withAlpha(tokens.info, tokens.isDark ? 0.34f : 0.20f));
    }

    private static void drawGlow(Canvas canvas, int w, int h, Paint p, float cx, float cy, float radius, int color) {
        if (radius <= 1f) return;
        p.setShader(new RadialGradient(cx, cy, radius,
                new int[]{color, MiOSGlassGeometry.scaleAlpha(color, 0.38f), 0x00000000},
                new float[]{0f, 0.48f, 1f}, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, w, h, p);
        p.setShader(null);
    }
}
