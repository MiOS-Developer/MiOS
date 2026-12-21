package io.mios.portal;

import android.graphics.Bitmap;
import android.graphics.BitmapShader;
import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.drawable.Drawable;
import android.os.Build;
import android.view.View;

/**
 * Live-pixel refractive frosted glass drawable for floating MiOS Portal chrome.
 *
 * On Android 13+ (API 33+, including Pixel 7 Pro Android 17), runs the AGSL
 * {@link MiOSHyprGlassShader} against the live downsampled {@link Bitmap} captured
 * from the real WebView / living wallpaper behind the view.
 * Falls back cleanly to translucent {@link MiOSGlassDrawable} on API 24-32 or when
 * no snapshot is available yet, and solid opaque fill when {@code reducedTransparency} is set.
 */
public final class MiOSGlassLayerDrawable extends Drawable {

    public interface BackdropProvider {
        Bitmap getBackdropBitmap();
        float getBackdropScaleX();
        float getBackdropScaleY();
        default int getBackdropInsetX() { return 0; }
        default int getBackdropInsetY() { return 0; }
        default MiOSHostedGlassMaterial getHostedGlassMaterial() { return null; }
    }

    private final View owner;
    private final MiOSThemeTokens tokens;
    private final MiOSGlassDrawable.Variant variant;
    private final float radiusPx;
    private final BackdropProvider provider;
    private final MiOSGlassDrawable fallback;
    private final Paint hostedFallbackPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path hostedFallbackPath = new Path();
    private final RectF hostedFallbackBounds = new RectF();
    private final Paint shaderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final int[] ownerLoc = new int[2];
    private final int[] rootLoc = new int[2];
    private final View rootReference;

    private Bitmap lastBitmap;
    private BitmapShader cachedShader;
    private Object agslShader; // MiOSHyprGlassShader on API 33+
    private Object lastUniforms; // MiOSHyprGlassShader.Uniforms on API 33+
    private boolean pressed;
    private boolean focused;

    public MiOSGlassLayerDrawable(
            View owner,
            View rootReference,
            MiOSThemeTokens tokens,
            MiOSGlassDrawable.Variant variant,
            float radiusPx,
            BackdropProvider provider) {
        this.owner = owner;
        this.rootReference = rootReference;
        this.tokens = tokens;
        this.variant = variant;
        this.radiusPx = radiusPx;
        this.provider = provider;
        this.fallback = new MiOSGlassDrawable(tokens, variant, radiusPx, true);

    }

    @Override
    public boolean isStateful() {
        return true;
    }

    @Override
    protected boolean onStateChange(int[] stateSet) {
        boolean p = false;
        boolean f = false;
        for (int s : stateSet) {
            if (s == android.R.attr.state_pressed) p = true;
            if (s == android.R.attr.state_focused) f = true;
        }
        boolean changed = (p != pressed || f != focused);
        pressed = p;
        focused = f;
        fallback.setState(stateSet);
        if (changed) invalidateSelf();
        return changed;
    }

    @Override
    public void draw(Canvas canvas) {
        Rect bounds = getBounds();
        if (bounds.isEmpty()) return;

        MiOSHostedGlassMaterial hosted = provider == null ? null : provider.getHostedGlassMaterial();
        if (hosted != null && (tokens.reducedTransparency || hosted.opaque)) {
            clearBackdropCache();
            drawHostedFallback(canvas, bounds, hosted, true);
            return;
        }
        if (tokens.reducedTransparency || Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU
                || provider == null) {
            clearBackdropCache();
            if (hosted != null) drawHostedFallback(canvas, bounds, hosted, false);
            else {
                fallback.setBounds(bounds);
                fallback.draw(canvas);
            }
            return;
        }

        Bitmap bmp = provider.getBackdropBitmap();
        if (bmp == null || bmp.isRecycled() || bmp.getWidth() < 4 || bmp.getHeight() < 4) {
            clearBackdropCache();
            if (hosted != null) drawHostedFallback(canvas, bounds, hosted, false);
            else {
                fallback.setBounds(bounds);
                fallback.draw(canvas);
            }
            return;
        }

        if (agslShader == null) agslShader = new MiOSHyprGlassShader();
        if (bmp != lastBitmap || cachedShader == null) {
            lastBitmap = bmp;
            cachedShader = new BitmapShader(bmp, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
        }

        owner.getLocationInWindow(ownerLoc);
        rootReference.getLocationInWindow(rootLoc);
        float offX = ownerLoc[0] - rootLoc[0] + bounds.left - provider.getBackdropInsetX();
        float offY = ownerLoc[1] - rootLoc[1] + bounds.top - provider.getBackdropInsetY();

        int fillColor = tokens.surfaceTint;
        float fillAlpha = Math.max(0f, tokens.fillPct / 100f);
        int outlineColor = tokens.glassOutline;
        float outlineAlpha = Math.max(0f, tokens.outlinePct / 100f);
        if (variant == MiOSGlassDrawable.Variant.RAISED) {
            fillColor = tokens.surfaceRaised;
            fillAlpha = Math.max(0.20f, tokens.fillPct / 100f + 0.04f);
        } else if (variant == MiOSGlassDrawable.Variant.ACTIVE_TAB) {
            fillColor = tokens.accent;
            fillAlpha = 0.20f;
            outlineColor = tokens.accent;
            outlineAlpha = 0.72f;
        } else if (variant == MiOSGlassDrawable.Variant.DANGER) {
            fillColor = tokens.error;
            fillAlpha = 0.20f;
            outlineColor = tokens.error;
            outlineAlpha = 0.58f;
        } else if (variant == MiOSGlassDrawable.Variant.PRIMARY) {
            fillColor = tokens.primaryBg;
            fillAlpha = 0.86f;
            outlineColor = tokens.primaryBg;
            outlineAlpha = 0.45f;
        }
        if (pressed) {
            fillAlpha = Math.min(0.95f, fillAlpha + 0.14f);
        }
        if (focused) {
            outlineColor = tokens.accent;
            outlineAlpha = 0.90f;
        }

        MiOSHyprGlassShader gs = (MiOSHyprGlassShader) agslShader;
        lastUniforms = gs.configure(
                cachedShader,
                bounds.width(),
                bounds.height(),
                offX,
                offY,
                provider.getBackdropScaleX(),
                provider.getBackdropScaleY(),
                radiusPx,
                tokens,
                fillColor,
                fillAlpha,
                outlineColor,
                outlineAlpha);
        if (hosted != null) gs.applyHostedMaterial(hosted);
        shaderPaint.setShader(gs.getShader());
        canvas.drawRect(bounds.left, bounds.top, bounds.right, bounds.bottom, shaderPaint);
    }

    private void drawHostedFallback(Canvas canvas, Rect bounds, MiOSHostedGlassMaterial hosted, boolean opaque) {
        hostedFallbackBounds.set(bounds);
        MiOSGlassDrawable.buildContour(hostedFallbackPath, hostedFallbackBounds, radiusPx, tokens.cornerPower);
        hostedFallbackPaint.setStyle(Paint.Style.FILL);
        hostedFallbackPaint.setColor(opaque ? hosted.solid : hosted.overlay);
        canvas.drawPath(hostedFallbackPath, hostedFallbackPaint);
        hostedFallbackPaint.setStyle(Paint.Style.STROKE);
        hostedFallbackPaint.setStrokeWidth(Math.max(1f, tokens.hairlinePx));
        hostedFallbackPaint.setColor(hosted.outline);
        canvas.drawPath(hostedFallbackPath, hostedFallbackPaint);
    }

    void clearBackdropCache() {
        if (lastBitmap == null && agslShader == null) return;
        shaderPaint.setShader(null);
        cachedShader = null;
        lastBitmap = null;
        lastUniforms = null;
        agslShader = null;
    }

    MiOSThemeTokens getTokensForTest() {
        return tokens;
    }

    MiOSHyprGlassShader.Uniforms getLastUniformsForTest() {
        return (MiOSHyprGlassShader.Uniforms) lastUniforms;
    }

    @Override
    public void setAlpha(int alpha) {
        shaderPaint.setAlpha(alpha);
        fallback.setAlpha(alpha);
        invalidateSelf();
    }

    @Override
    public void setColorFilter(ColorFilter colorFilter) {
        shaderPaint.setColorFilter(colorFilter);
        fallback.setColorFilter(colorFilter);
        invalidateSelf();
    }

    @Override
    @SuppressWarnings("deprecation")
    public int getOpacity() {
        return PixelFormat.TRANSLUCENT;
    }
}
