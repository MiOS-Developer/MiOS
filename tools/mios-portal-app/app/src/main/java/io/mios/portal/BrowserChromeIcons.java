package io.mios.portal;

import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.SweepGradient;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;

/**
 * Android-specific browser security indicators, dynamic tab count and agent glow.
 * Common action geometry lives in the generated MiOS application glyph vectors.
 */
public final class BrowserChromeIcons {

    public enum Kind { LOCK, GLOBE, WARNING, ERROR }

    private BrowserChromeIcons() {}

    public static Drawable of(Kind kind, int color) {
        return new IconDrawable(kind, color);
    }

    public static Drawable tabCount(Drawable shape, int count, int color) {
        return new TabCountDrawable(shape, count, color);
    }

    private static final class TabCountDrawable extends Drawable {
        private final Drawable shape;
        private final String label;
        private final Paint ink = new Paint(Paint.ANTI_ALIAS_FLAG);

        TabCountDrawable(Drawable shape, int count, int color) {
            this.shape = shape;
            this.label = count > 99 ? "+" : String.valueOf(Math.max(0, count));
            ink.setTypeface(Typeface.create(Typeface.DEFAULT, Typeface.BOLD));
            ink.setTextAlign(Paint.Align.CENTER);
            ink.setColor(color);
        }

        @Override public int getIntrinsicWidth() { return shape.getIntrinsicWidth(); }
        @Override public int getIntrinsicHeight() { return shape.getIntrinsicHeight(); }

        @Override public void draw(Canvas canvas) {
            Rect bounds = getBounds();
            if (bounds.isEmpty()) return;
            shape.setBounds(bounds);
            shape.draw(canvas);
            // Center the count inside the foreground tab of the shared 24-unit canvas.
            float cell = Math.min(bounds.width(), bounds.height());
            ink.setTextSize(cell * (label.length() > 1 ? 0.27f : 0.34f));
            Paint.FontMetrics fm = ink.getFontMetrics();
            canvas.drawText(label, bounds.left + bounds.width() * (10f / 24f),
                    bounds.top + bounds.height() * (14f / 24f) - (fm.ascent + fm.descent) / 2f, ink);
        }

        @Override public void setAlpha(int alpha) { shape.setAlpha(alpha); ink.setAlpha(alpha); invalidateSelf(); }
        @Override public void setColorFilter(ColorFilter filter) {
            shape.setColorFilter(filter);
            ink.setColorFilter(filter);
            invalidateSelf();
        }
        @Override @SuppressWarnings("deprecation") public int getOpacity() { return PixelFormat.TRANSLUCENT; }
    }

    public static AgentGlowRingDrawable agentGlowRing(MiOSThemeTokens tokens, float cornerRadiusPx) {
        return new AgentGlowRingDrawable(tokens, cornerRadiusPx);
    }

    /**
     * SSOT {@code [nanokvm.ai_mode].agent_glow} perimeter ring: renders the 3-stop palette
     * ({@code cursor}, {@code ansi_12_bright_blue}, {@code accent}) at {@code paused_alpha_pct} (45%)
     * when idle or 100% animated sweep when AI Mode / Tools is active.
     */
    public static final class AgentGlowRingDrawable extends Drawable {
        private final MiOSThemeTokens tokens;
        private final float cornerRadiusPx;
        private final Paint ringPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final RectF box = new RectF();
        private final Matrix matrix = new Matrix();
        private SweepGradient gradient;
        private int lastW = -1;
        private int lastH = -1;
        private boolean active = false;
        private float angleDeg = 0f;

        AgentGlowRingDrawable(MiOSThemeTokens tokens, float cornerRadiusPx) {
            this.tokens = tokens;
            this.cornerRadiusPx = cornerRadiusPx;
            ringPaint.setStyle(Paint.Style.STROKE);
        }

        public void setActive(boolean active) {
            if (this.active != active) {
                this.active = active;
                invalidateSelf();
            }
        }

        public void setAngleDeg(float angleDeg) {
            this.angleDeg = angleDeg;
            invalidateSelf();
        }

        @Override
        public void draw(Canvas canvas) {
            if (!tokens.agentGlowEnabled) return;
            Rect b = getBounds();
            if (b.isEmpty()) return;
            float strokeW = Math.max(tokens.hairlinePx * 1.5f, tokens.dp(1.5f));
            float inset = strokeW * 0.5f + tokens.dp(1f);
            box.set(b.left + inset, b.top + inset, b.right - inset, b.bottom - inset);
            if (box.width() <= strokeW || box.height() <= strokeW) return;

            ringPaint.setStrokeWidth(strokeW);
            float alpha = active ? 1.0f : Math.max(0.05f, Math.min(1.0f, tokens.agentGlowPausedAlphaPct / 100f));
            ringPaint.setAlpha(Math.round(alpha * 255f));

            if (tokens.reducedTransparency) {
                ringPaint.setShader(null);
                ringPaint.setColor(tokens.agentGlow0);
            } else {
                if (gradient == null || lastW != b.width() || lastH != b.height()) {
                    lastW = b.width();
                    lastH = b.height();
                    int[] colors = {tokens.agentGlow0, tokens.agentGlow1, tokens.agentGlow2, tokens.agentGlow0};
                    gradient = new SweepGradient(b.exactCenterX(), b.exactCenterY(), colors, null);
                }
                matrix.setRotate(angleDeg, b.exactCenterX(), b.exactCenterY());
                gradient.setLocalMatrix(matrix);
                ringPaint.setShader(gradient);
            }
            float r = Math.min(cornerRadiusPx, Math.min(box.width(), box.height()) * 0.5f);
            canvas.drawRoundRect(box, r, r, ringPaint);
        }

        @Override
        public void setAlpha(int alpha) {
            ringPaint.setAlpha(alpha);
            invalidateSelf();
        }

        @Override
        public void setColorFilter(ColorFilter colorFilter) {
            ringPaint.setColorFilter(colorFilter);
            invalidateSelf();
        }

        @Override
        @SuppressWarnings("deprecation")
        public int getOpacity() {
            return PixelFormat.TRANSLUCENT;
        }
    }

    private static final class IconDrawable extends Drawable {
        private final Kind kind;
        private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path path = new Path();
        private final RectF box = new RectF();

        IconDrawable(Kind kind, int color) {
            this.kind = kind;
            stroke.setStyle(Paint.Style.STROKE);
            stroke.setStrokeCap(Paint.Cap.ROUND);
            stroke.setStrokeJoin(Paint.Join.ROUND);
            stroke.setColor(color);
            fill.setStyle(Paint.Style.FILL);
            fill.setColor(color);
        }

        @Override
        public void draw(Canvas canvas) {
            Rect b = getBounds();
            if (b.isEmpty()) return;
            float size = Math.min(b.width(), b.height());
            float pad = size * 0.22f;
            float cx = b.exactCenterX();
            float cy = b.exactCenterY();
            float r = (size / 2f) - pad;
            float sw = Math.max(1.8f, size * 0.075f);
            stroke.setStrokeWidth(sw);
            path.reset();

            switch (kind) {
                case LOCK:
                    box.set(cx - r * 0.40f, cy - r * 0.74f, cx + r * 0.40f, cy + r * 0.05f);
                    canvas.drawArc(box, 180f, 180f, false, stroke);
                    box.set(cx - r * 0.58f, cy - r * 0.10f, cx + r * 0.58f, cy + r * 0.74f);
                    canvas.drawRoundRect(box, r * 0.18f, r * 0.18f, stroke);
                    canvas.drawCircle(cx, cy + r * 0.32f, sw * 0.85f, fill);
                    break;
                case GLOBE:
                    canvas.drawCircle(cx, cy, r * 0.72f, stroke);
                    box.set(cx - r * 0.34f, cy - r * 0.72f, cx + r * 0.34f, cy + r * 0.72f);
                    canvas.drawOval(box, stroke);
                    canvas.drawLine(cx - r * 0.70f, cy, cx + r * 0.70f, cy, stroke);
                    break;
                case WARNING:
                    path.moveTo(cx, cy - r * 0.74f);
                    path.lineTo(cx + r * 0.76f, cy + r * 0.66f);
                    path.lineTo(cx - r * 0.76f, cy + r * 0.66f);
                    path.close();
                    canvas.drawPath(path, stroke);
                    canvas.drawLine(cx, cy - r * 0.22f, cx, cy + r * 0.20f, stroke);
                    canvas.drawCircle(cx, cy + r * 0.44f, sw * 0.65f, fill);
                    break;
                case ERROR:
                    canvas.drawCircle(cx, cy, r * 0.72f, stroke);
                    canvas.drawLine(cx, cy - r * 0.32f, cx, cy + r * 0.10f, stroke);
                    canvas.drawCircle(cx, cy + r * 0.38f, sw * 0.7f, fill);
                    break;
            }
        }

        @Override
        public void setAlpha(int alpha) {
            stroke.setAlpha(alpha);
            fill.setAlpha(alpha);
            invalidateSelf();
        }

        @Override
        public void setColorFilter(ColorFilter colorFilter) {
            stroke.setColorFilter(colorFilter);
            fill.setColorFilter(colorFilter);
            invalidateSelf();
        }

        @Override
        @SuppressWarnings("deprecation")
        public int getOpacity() {
            return PixelFormat.TRANSLUCENT;
        }
    }
}
