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
 * Living ambient backdrop matching {@code styles.ts} {@code --mh-backdrop}:
 * layered radial glows derived strictly from MiOS SSOT palette tokens.
 * Applies hardware {@link RenderEffect} blur on Android 12+ (API 31+) when
 * reduced transparency is disabled.
 */
public final class MiOSBackdropView extends View {

    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private MiOSThemeTokens tokens;

    public MiOSBackdropView(Context context, MiOSThemeTokens tokens) {
        super(context);
        setWillNotDraw(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        applyTokens(tokens);
    }

    public void applyTokens(MiOSThemeTokens tokens) {
        this.tokens = tokens;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (!tokens.reducedTransparency && tokens.frostSigmaPx > 0f) {
                float blurPx = Math.max(12f, tokens.frostSigmaPx * tokens.density * 4f);
                setRenderEffect(RenderEffect.createBlurEffect(blurPx, blurPx, Shader.TileMode.CLAMP));
            } else {
                setRenderEffect(null);
            }
        }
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

        float fade = Math.max(0.35f, Math.min(1f, tokens.backdropFadePct / 100f));
        float maxDim = Math.max(w, h);
        drawGlow(canvas, w * 0.12f, -h * 0.04f, maxDim * 0.78f * fade, tokens.backdropGlowAccent);
        drawGlow(canvas, w * 0.98f, h * 0.04f, maxDim * 0.85f * fade, tokens.backdropGlowPanel);
        drawGlow(canvas, w * 0.96f, h * 0.62f, maxDim * 0.68f * fade, tokens.backdropGlowOk);
        drawGlow(canvas, w * 0.08f, h * 0.94f, maxDim * 0.72f * fade, tokens.backdropGlowWarm);
    }

    private void drawGlow(Canvas canvas, float cx, float cy, float radius, int color) {
        if (radius <= 1f) return;
        paint.setShader(new RadialGradient(cx, cy, radius, color, 0x00000000, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, getWidth(), getHeight(), paint);
        paint.setShader(null);
    }
}
