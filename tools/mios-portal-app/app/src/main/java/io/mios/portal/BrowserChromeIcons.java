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
 * Crisp Canvas-drawn vector icons tinted to MiOS SSOT ink colors.
 * Zero emoji, zero missing font glyphs, zero external icon library dependencies.
 */
public final class BrowserChromeIcons {

    public enum Kind {
        BACK, FORWARD, HOME, RELOAD, STOP, CLOSE, PLUS, SETTINGS,
        LOCK, GLOBE, WARNING, ERROR, TABS, TOOLS, CAMERA, CAMERA_STOP, MICROPHONE, VIEWFINDER
    }

    private BrowserChromeIcons() {
    }

    public static Drawable of(Kind kind, int color) {
        return new IconDrawable(kind, color, 1);
    }

    public static Drawable tabCount(int count, int color) {
        return new IconDrawable(Kind.TABS, color, count);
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
        private final int count;
        private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path path = new Path();
        private final RectF box = new RectF();

        IconDrawable(Kind kind, int color, int count) {
            this.kind = kind;
            this.count = count;
            stroke.setStyle(Paint.Style.STROKE);
            stroke.setStrokeCap(Paint.Cap.ROUND);
            stroke.setStrokeJoin(Paint.Join.ROUND);
            stroke.setColor(color);
            fill.setStyle(Paint.Style.FILL);
            fill.setColor(color);
            fill.setTextAlign(Paint.Align.CENTER);
            fill.setTypeface(Typeface.create(Typeface.DEFAULT, Typeface.BOLD));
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
                case BACK:
                    path.moveTo(cx + r * 0.28f, cy - r * 0.65f);
                    path.lineTo(cx - r * 0.36f, cy);
                    path.lineTo(cx + r * 0.28f, cy + r * 0.65f);
                    canvas.drawPath(path, stroke);
                    break;
                case FORWARD:
                    path.moveTo(cx - r * 0.28f, cy - r * 0.65f);
                    path.lineTo(cx + r * 0.36f, cy);
                    path.lineTo(cx - r * 0.28f, cy + r * 0.65f);
                    canvas.drawPath(path, stroke);
                    break;
                case HOME:
                    path.moveTo(cx - r * 0.78f, cy - r * 0.04f);
                    path.lineTo(cx, cy - r * 0.76f);
                    path.lineTo(cx + r * 0.78f, cy - r * 0.04f);
                    path.moveTo(cx - r * 0.56f, cy - r * 0.12f);
                    path.lineTo(cx - r * 0.56f, cy + r * 0.72f);
                    path.lineTo(cx + r * 0.56f, cy + r * 0.72f);
                    path.lineTo(cx + r * 0.56f, cy - r * 0.12f);
                    canvas.drawPath(path, stroke);
                    break;
                case RELOAD:
                    box.set(cx - r * 0.68f, cy - r * 0.68f, cx + r * 0.68f, cy + r * 0.68f);
                    canvas.drawArc(box, -55f, 290f, false, stroke);
                    float ax = cx + (float) Math.cos(Math.toRadians(-55)) * r * 0.68f;
                    float ay = cy + (float) Math.sin(Math.toRadians(-55)) * r * 0.68f;
                    path.moveTo(ax - r * 0.32f, ay - r * 0.04f);
                    path.lineTo(ax + r * 0.04f, ay + r * 0.02f);
                    path.lineTo(ax - r * 0.02f, ay - r * 0.34f);
                    canvas.drawPath(path, stroke);
                    break;
                case STOP:
                case CLOSE:
                    canvas.drawLine(cx - r * 0.52f, cy - r * 0.52f, cx + r * 0.52f, cy + r * 0.52f, stroke);
                    canvas.drawLine(cx + r * 0.52f, cy - r * 0.52f, cx - r * 0.52f, cy + r * 0.52f, stroke);
                    break;
                case PLUS:
                    canvas.drawLine(cx - r * 0.62f, cy, cx + r * 0.62f, cy, stroke);
                    canvas.drawLine(cx, cy - r * 0.62f, cx, cy + r * 0.62f, stroke);
                    break;
                case CAMERA:
                case CAMERA_STOP:
                    box.set(cx - r * 0.82f, cy - r * 0.46f, cx + r * 0.82f, cy + r * 0.61f);
                    canvas.drawRoundRect(box, r * 0.22f, r * 0.22f, stroke);
                    if (kind == Kind.CAMERA_STOP) {
                        canvas.drawRect(cx - r * 0.23f, cy - r * 0.15f,
                                cx + r * 0.23f, cy + r * 0.31f, fill);
                    } else {
                        canvas.drawCircle(cx, cy + r * 0.08f, r * 0.28f, stroke);
                    }
                    canvas.drawLine(cx - r * 0.33f, cy - r * 0.68f,
                            cx + r * 0.33f, cy - r * 0.68f, stroke);
                    break;
                case VIEWFINDER:
                    for (int sx : new int[]{-1, 1}) for (int sy : new int[]{-1, 1}) {
                        path.moveTo(cx + sx * r * 0.30f, cy + sy * r * 0.72f);
                        path.lineTo(cx + sx * r * 0.80f, cy + sy * r * 0.72f);
                        path.lineTo(cx + sx * r * 0.80f, cy + sy * r * 0.22f);
                    }
                    canvas.drawPath(path, stroke);
                    break;
                case MICROPHONE:
                    box.set(cx - r * 0.28f, cy - r * 0.77f, cx + r * 0.28f, cy + r * 0.28f);
                    canvas.drawRoundRect(box, r * 0.28f, r * 0.28f, stroke);
                    box.set(cx - r * 0.55f, cy - r * 0.42f, cx + r * 0.55f, cy + r * 0.56f);
                    canvas.drawArc(box, 0f, 180f, false, stroke);
                    canvas.drawLine(cx, cy + r * 0.56f, cx, cy + r * 0.84f, stroke);
                    break;
                case SETTINGS:
                    float y1 = cy - r * 0.44f, y2 = cy, y3 = cy + r * 0.44f;
                    canvas.drawLine(cx - r * 0.7f, y1, cx + r * 0.7f, y1, stroke);
                    canvas.drawLine(cx - r * 0.7f, y2, cx + r * 0.7f, y2, stroke);
                    canvas.drawLine(cx - r * 0.7f, y3, cx + r * 0.7f, y3, stroke);
                    canvas.drawCircle(cx - r * 0.25f, y1, sw * 1.15f, fill);
                    canvas.drawCircle(cx + r * 0.28f, y2, sw * 1.15f, fill);
                    canvas.drawCircle(cx - r * 0.08f, y3, sw * 1.15f, fill);
                    break;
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
                case TABS:
                    box.set(cx - r * 0.66f, cy - r * 0.66f, cx + r * 0.66f, cy + r * 0.66f);
                    canvas.drawRoundRect(box, r * 0.26f, r * 0.26f, stroke);
                    String label = count > 99 ? "+" : String.valueOf(Math.max(1, count));
                    fill.setTextSize(r * (label.length() > 1 ? 0.78f : 0.94f));
                    Paint.FontMetrics fm = fill.getFontMetrics();
                    canvas.drawText(label, cx, cy - (fm.ascent + fm.descent) / 2f, fill);
                    break;
                case TOOLS:
                    float cell = r * 0.48f;
                    float gap = r * 0.24f;
                    float cr = cell * 0.36f;
                    box.set(cx - gap - cell, cy - gap - cell, cx - gap, cy - gap);
                    canvas.drawRoundRect(box, cr, cr, stroke);
                    box.set(cx + gap, cy - gap - cell, cx + gap + cell, cy - gap);
                    canvas.drawRoundRect(box, cr, cr, stroke);
                    box.set(cx - gap - cell, cy + gap, cx - gap, cy + gap + cell);
                    canvas.drawRoundRect(box, cr, cr, stroke);
                    box.set(cx + gap, cy + gap, cx + gap + cell, cy + gap + cell);
                    canvas.drawRoundRect(box, cr, cr, stroke);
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
