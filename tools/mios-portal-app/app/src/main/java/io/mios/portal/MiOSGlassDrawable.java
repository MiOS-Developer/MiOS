package io.mios.portal;

import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.drawable.Drawable;

/**
 * Hardware-accelerated native Android drawable matching MiOS desktop glass surfaces
 * ({@code GlassSurface.qml} + {@code hyprglass} "mios" preset + {@code portal_glass.py}).
 */
public final class MiOSGlassDrawable extends Drawable {

    public enum Variant {
        STANDARD, RAISED, PRIMARY, SUBTLE, ACTIVE_TAB, DANGER, KEYBOARD
    }

    private final MiOSThemeTokens tokens;
    private final Variant variant;
    private final float radiusOverridePx;
    private final boolean drawElevation;
    private final Path outerPath = new Path();
    private final Path innerPath = new Path();
    private final RectF rect = new RectF();
    private final RectF insetRect = new RectF();
    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private boolean pressed;
    private boolean focused;
    private int customAlpha = 255;

    public MiOSGlassDrawable(MiOSThemeTokens tokens, Variant variant, float radiusOverridePx, boolean drawElevation) {
        this.tokens = tokens;
        this.variant = variant;
        this.radiusOverridePx = radiusOverridePx;
        this.drawElevation = drawElevation;
    }

    public static MiOSGlassDrawable standard(MiOSThemeTokens tokens) {
        return new MiOSGlassDrawable(tokens, Variant.STANDARD, tokens.cornerRadiusPx, true);
    }

    public static MiOSGlassDrawable raised(MiOSThemeTokens tokens) {
        return new MiOSGlassDrawable(tokens, Variant.RAISED, tokens.cornerRadiusPx, true);
    }

    public static MiOSGlassDrawable pill(MiOSThemeTokens tokens, Variant variant) {
        return new MiOSGlassDrawable(tokens, variant, tokens.cornerRadiusPx, false);
    }

    @Override
    public boolean isStateful() {
        return true;
    }

    @Override
    protected boolean onStateChange(int[] stateSet) {
        boolean newPressed = false;
        boolean newFocused = false;
        for (int s : stateSet) {
            if (s == android.R.attr.state_pressed) newPressed = true;
            if (s == android.R.attr.state_focused) newFocused = true;
        }
        if (newPressed != pressed || newFocused != focused) {
            pressed = newPressed;
            focused = newFocused;
            invalidateSelf();
            return true;
        }
        return false;
    }

    @Override
    public void draw(Canvas canvas) {
        Rect bounds = getBounds();
        if (bounds.isEmpty()) return;

        float inset = drawElevation ? Math.min(tokens.dp(2f), Math.min(bounds.width(), bounds.height()) * 0.08f) : 0f;
        float topInset = drawElevation ? tokens.dp(1f) : 0f;
        float bottomInset = drawElevation ? tokens.dp(3f) : 0f;
        rect.set(bounds.left + inset, bounds.top + topInset, bounds.right - inset, bounds.bottom - bottomInset);
        if (rect.isEmpty()) return;

        float maxR = Math.min(rect.width(), rect.height()) / 2f;
        float r = Math.max(0f, Math.min(radiusOverridePx >= 0f ? radiusOverridePx : tokens.cornerRadiusPx, maxR));
        buildContour(outerPath, rect, r, tokens.cornerPower);

        boolean opaque = tokens.reducedTransparency || (variant == Variant.KEYBOARD && !tokens.keyboardAcrylic);
        if (drawElevation && !opaque) {
            int shadowBase = tokens.glassElevationShadow;
            for (int i = 3; i >= 1; i--) {
                float expand = i * tokens.dp(1.2f);
                insetRect.set(rect.left - expand * 0.4f, rect.top + i * tokens.dp(0.8f),
                        rect.right + expand * 0.4f, rect.bottom + expand);
                buildContour(innerPath, insetRect, r + expand * 0.5f, tokens.cornerPower);
                paint.reset();
                paint.setAntiAlias(true);
                paint.setStyle(Paint.Style.FILL);
                float falloff = (4 - i) / 9f;
                paint.setColor(MiOSGlassGeometry.scaleAlpha(shadowBase, falloff * (customAlpha / 255f)));
                canvas.drawPath(innerPath, paint);
            }
        }

        int saveCount = canvas.save();
        canvas.clipPath(outerPath);

        if (opaque) {
            paint.reset();
            paint.setAntiAlias(true);
            paint.setStyle(Paint.Style.FILL);
            paint.setColor(applyAlpha(resolveSolidBaseColor()));
            canvas.drawRect(rect, paint);
        } else {
            paint.reset();
            paint.setAntiAlias(true);
            paint.setStyle(Paint.Style.FILL);
            paint.setColor(applyAlpha(resolveFillColor()));
            canvas.drawRect(rect, paint);

            if (variant != Variant.PRIMARY) {
                paint.setColor(applyAlpha(tokens.glassTint));
                canvas.drawRect(rect, paint);
            }

            drawSpecularSweep(canvas, rect);

            if (tokens.chromaticAberration > 0.01f && variant != Variant.SUBTLE) {
                float edgeBand = Math.max(tokens.hairlinePx * 2f, Math.min(rect.height() * 0.22f, tokens.edgePassWidthPx));
                paint.setShader(new LinearGradient(
                        rect.left, rect.top, rect.left, rect.top + edgeBand,
                        applyAlpha(tokens.glassChromaTop), 0x00000000, Shader.TileMode.CLAMP));
                canvas.drawRect(rect.left, rect.top, rect.right, rect.top + edgeBand, paint);
                paint.setShader(new LinearGradient(
                        rect.left, rect.bottom - edgeBand, rect.left, rect.bottom,
                        0x00000000, applyAlpha(tokens.glassChromaBottom), Shader.TileMode.CLAMP));
                canvas.drawRect(rect.left, rect.bottom - edgeBand, rect.right, rect.bottom, paint);
                paint.setShader(null);
            }

            float[] bevel = MiOSGlassGeometry.bevelOffset(tokens.bevelAngleDeg, tokens.bevelSizePx);
            float bevelBand = Math.max(tokens.hairlinePx, Math.min(rect.height() * 0.35f, tokens.bevelSizePx));
            if (bevel[1] >= 0f) {
                paint.setShader(new LinearGradient(
                        rect.left, rect.top, rect.left + bevel[0], rect.top + bevelBand,
                        applyAlpha(tokens.glassBevelLight), 0x00000000, Shader.TileMode.CLAMP));
                canvas.drawRect(rect.left, rect.top, rect.right, rect.top + bevelBand, paint);
                paint.setShader(new LinearGradient(
                        rect.left, rect.bottom - bevelBand, rect.left - bevel[0], rect.bottom,
                        0x00000000, applyAlpha(tokens.glassBevelShadow), Shader.TileMode.CLAMP));
                canvas.drawRect(rect.left, rect.bottom - bevelBand, rect.right, rect.bottom, paint);
            } else {
                paint.setShader(new LinearGradient(
                        rect.left, rect.bottom - bevelBand, rect.left, rect.bottom,
                        0x00000000, applyAlpha(tokens.glassBevelLight), Shader.TileMode.CLAMP));
                canvas.drawRect(rect.left, rect.bottom - bevelBand, rect.right, rect.bottom, paint);
            }
            paint.setShader(null);
        }

        if (pressed) {
            paint.reset();
            paint.setAntiAlias(true);
            paint.setStyle(Paint.Style.FILL);
            paint.setColor(applyAlpha(tokens.glassActive));
            canvas.drawRect(rect, paint);
        }

        if (!opaque && r > tokens.hairlinePx) {
            float half = tokens.hairlinePx * 1.1f;
            insetRect.set(rect.left + half, rect.top + half, rect.right - half, rect.bottom - half);
            buildContour(innerPath, insetRect, Math.max(0f, r - half), tokens.cornerPower);
            paint.reset();
            paint.setAntiAlias(true);
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeWidth(tokens.hairlinePx);
            paint.setColor(applyAlpha(variant == Variant.ACTIVE_TAB
                    ? MiOSGlassGeometry.withAlpha(tokens.accent, 0.72f)
                    : tokens.glassFresnel));
            canvas.drawPath(innerPath, paint);
        }

        canvas.restoreToCount(saveCount);

        paint.reset();
        paint.setAntiAlias(true);
        paint.setStyle(Paint.Style.STROKE);
        if (focused) {
            paint.setStrokeWidth(tokens.focusWidthPx);
            paint.setColor(applyAlpha(tokens.accent));
        } else if (variant == Variant.ACTIVE_TAB) {
            paint.setStrokeWidth(Math.max(tokens.hairlinePx * 1.5f, tokens.focusWidthPx * 0.8f));
            paint.setColor(applyAlpha(tokens.accent));
        } else if (variant == Variant.DANGER) {
            paint.setStrokeWidth(tokens.hairlinePx);
            paint.setColor(applyAlpha(MiOSGlassGeometry.withAlpha(tokens.error, 0.55f)));
        } else {
            paint.setStrokeWidth(tokens.hairlinePx);
            paint.setColor(applyAlpha(variant == Variant.KEYBOARD
                    ? MiOSGlassGeometry.withAlpha(tokens.subtle, tokens.outlinePct / 100f) : tokens.glassOutline));
        }
        canvas.drawPath(outerPath, paint);
    }

    private void drawSpecularSweep(Canvas canvas, RectF r) {
        double angleRad = Math.toRadians(tokens.specularAngleDeg);
        float dx = (float) Math.sin(angleRad);
        float dy = (float) Math.cos(angleRad);
        float span = Math.max(tokens.edgePassWidthPx * 2.5f, Math.min(r.height() * 0.45f, tokens.dp(28f)));
        float cx = r.centerX();
        float x0 = r.left + (r.width() * 0.5f) * (1f - dx);
        float y0 = dy >= 0f ? r.top : r.bottom;
        float x1 = x0 + dx * span;
        float y1 = y0 + (dy >= 0f ? 1f : -1f) * span;
        if (Math.abs(x1 - x0) < 0.5f && Math.abs(y1 - y0) < 0.5f) {
            y1 = y0 + span;
        }
        int specColor = variant == Variant.PRIMARY
                ? MiOSGlassGeometry.scaleAlpha(tokens.glassSpecular, 0.75f)
                : tokens.glassSpecular;
        paint.setShader(new LinearGradient(x0, y0, cx + (x1 - cx), y1,
                applyAlpha(specColor), 0x00000000, Shader.TileMode.CLAMP));
        canvas.drawRect(r, paint);
        paint.setShader(null);
    }

    private int resolveFillColor() {
        switch (variant) {
            case KEYBOARD: return MiOSKeyboardGlass.panelFill(tokens.keyboardBg, tokens.keyboardPanelPct, false);
            case RAISED: return tokens.surfaceRaised;
            case PRIMARY: return MiOSGlassGeometry.withAlpha(tokens.primaryBg, 0.90f);
            case SUBTLE: return tokens.glassHover;
            case ACTIVE_TAB: return MiOSGlassGeometry.compositeOver(tokens.surfaceRaised,
                    MiOSGlassGeometry.withAlpha(tokens.accent, 0.16f));
            case DANGER: return MiOSGlassGeometry.compositeOver(tokens.surfaceRaised,
                    MiOSGlassGeometry.withAlpha(tokens.error, 0.16f));
            case STANDARD:
            default: return tokens.glassFill;
        }
    }

    private int resolveSolidBaseColor() {
        switch (variant) {
            case KEYBOARD: return MiOSKeyboardGlass.panelFill(tokens.keyboardBg, tokens.keyboardPanelPct, true);
            case PRIMARY: return tokens.primaryBg;
            case ACTIVE_TAB: return MiOSGlassGeometry.compositeOver(tokens.surfaceSolid,
                    MiOSGlassGeometry.withAlpha(tokens.accent, 0.20f));
            case DANGER: return MiOSGlassGeometry.compositeOver(tokens.surfaceSolid,
                    MiOSGlassGeometry.withAlpha(tokens.error, 0.22f));
            case SUBTLE: return tokens.surfaceTint;
            case RAISED:
            case STANDARD:
            default: return tokens.surfaceSolid;
        }
    }

    private int applyAlpha(int color) {
        return customAlpha >= 255 ? color : MiOSGlassGeometry.scaleAlpha(color, customAlpha / 255f);
    }

    static void buildContour(Path path, RectF bounds, float radius, float power) {
        path.reset();
        float r = Math.max(0f, Math.min(radius, Math.min(bounds.width(), bounds.height()) / 2f));
        float k = MiOSGlassGeometry.superellipseHandle(power);
        if (k <= 0f || r <= 0.5f) {
            path.addRoundRect(bounds, r, r, Path.Direction.CW);
            return;
        }
        float left = bounds.left, top = bounds.top, right = bounds.right, bottom = bounds.bottom;
        float c = r * (1f - k);
        path.moveTo(left + r, top);
        path.lineTo(right - r, top);
        path.cubicTo(right - c, top, right, top + c, right, top + r);
        path.lineTo(right, bottom - r);
        path.cubicTo(right, bottom - c, right - c, bottom, right - r, bottom);
        path.lineTo(left + r, bottom);
        path.cubicTo(left + c, bottom, left, bottom - c, left, bottom - r);
        path.lineTo(left, top + r);
        path.cubicTo(left, top + c, left + c, top, left + r, top);
        path.close();
    }

    @Override
    public void setAlpha(int alpha) {
        this.customAlpha = Math.max(0, Math.min(255, alpha));
        invalidateSelf();
    }

    @Override
    public void setColorFilter(ColorFilter colorFilter) {
        paint.setColorFilter(colorFilter);
        invalidateSelf();
    }

    @Override
    @SuppressWarnings("deprecation")
    public int getOpacity() {
        return PixelFormat.TRANSLUCENT;
    }
}
