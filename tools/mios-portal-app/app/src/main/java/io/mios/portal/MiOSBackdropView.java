package io.mios.portal;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RadialGradient;
import android.graphics.RenderEffect;
import android.graphics.Shader;
import android.os.Build;
import android.view.View;

/**
 * Living mesh-gradient wallpaper matching {@code usr/share/mios/branding/living-wallpaper.wgsl}
 * and {@code styles.ts} {@code --mh-backdrop}: slow luminous SSOT palette orbs drifting smoothly
 * behind MiOS frosted glass chrome. Respects {@code reducedTransparency}.
 */
public final class MiOSBackdropView extends View {

    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private MiOSThemeTokens tokens;
    private float phase = 0f;

    public MiOSBackdropView(Context context, MiOSThemeTokens tokens) {
        super(context);
        setWillNotDraw(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        applyTokens(tokens);
    }

    public void applyTokens(MiOSThemeTokens tokens) {
        this.tokens = tokens;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (!tokens.reducedTransparency && tokens.frostSigmaPx > 0.001f) {
                float blurPx = tokens.frostSigmaPx * tokens.density;
                setRenderEffect(RenderEffect.createBlurEffect(blurPx, blurPx, Shader.TileMode.CLAMP));
            } else {
                setRenderEffect(null);
            }
        }
        invalidate();
    }

    public void setPhase(float phase) {
        this.phase = phase;
        invalidate();
    }

    @Override
    protected void onDraw(Canvas canvas) {
        if (tokens == null) return;
        int w = getWidth();
        int h = getHeight();
        if (w <= 0 || h <= 0) return;

        canvas.drawColor(tokens.pageBg);
        if (tokens.reducedTransparency) {
            return;
        }

        float maxDim = Math.max(w, h);
        // Moving mesh centers echoing living-wallpaper.wgsl (speed 0.4)
        float t = phase * 0.4f;
        float p1x = (float) (0.22 + 0.14 * Math.sin(t)) * w;
        float p1y = (float) (0.18 + 0.08 * Math.cos(t * 1.5)) * h;
        float p2x = (float) (0.84 + 0.10 * Math.cos(t * 1.2)) * w;
        float p2y = (float) (0.28 - 0.10 * Math.sin(t * 0.8)) * h;
        float p3x = (float) (0.76 + 0.12 * Math.sin(t * 0.9)) * w;
        float p3y = (float) (0.78 + 0.10 * Math.cos(t * 1.1)) * h;
        float p4x = (float) (0.16 + 0.10 * Math.cos(t * 0.7)) * w;
        float p4y = (float) (0.86 + 0.06 * Math.sin(t * 1.3)) * h;

        drawGlow(canvas, p1x, p1y, maxDim * 0.56f, MiOSGlassGeometry.scaleAlpha(tokens.backdropGlowAccent, 1.35f));
        drawGlow(canvas, p2x, p2y, maxDim * 0.62f, MiOSGlassGeometry.scaleAlpha(tokens.backdropGlowPanel, 1.25f));
        drawGlow(canvas, p3x, p3y, maxDim * 0.58f, MiOSGlassGeometry.scaleAlpha(tokens.backdropGlowOk, 1.20f));
        drawGlow(canvas, p4x, p4y, maxDim * 0.52f, MiOSGlassGeometry.scaleAlpha(tokens.backdropGlowWarm, 1.30f));
    }

    private void drawGlow(Canvas canvas, float cx, float cy, float radius, int color) {
        if (radius <= 1f) return;
        paint.setShader(new RadialGradient(cx, cy, radius, color, 0x00000000, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, getWidth(), getHeight(), paint);
        paint.setShader(null);
    }
}
