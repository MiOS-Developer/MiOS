package io.mios.portal;

import android.content.Context;
import android.content.pm.LauncherActivityInfo;
import android.content.pm.LauncherApps;
import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.drawable.Drawable;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.util.LruCache;
import android.widget.ImageView;

import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Async {@link LruCache}-backed app icon loader plus crisp Canvas-drawn MiOS launcher glyphs.
 * Zero emoji, zero missing font glyphs, zero third-party image libraries.
 */
public final class LauncherIcons {

    public enum Glyph {
        DRAWER_GRID, BELL, POWER, AI, FILES, SOFTWARE, BATTERY, BATTERY_CHARGING,
        SEARCH,
        TERMINAL,
        PORTAL,
        TAILSCALE,
        VPN_SHIELD,
        WIFI,
        CELL,
        OFFLINE,
        PIN,
        INFO,
        SLIDERS,
        HOME_OS,
        SUN,
        MOON,
        CLOSE,
        CHEVRON_DOWN
    }

    private static final int MAX_CACHE_ENTRIES = 96;

    private final Context appContext;
    private final LauncherApps launcherApps;
    private final int densityDpi;
    private final LruCache<String, Drawable> cache = new LruCache<>(MAX_CACHE_ENTRIES);
    private final Map<String, LauncherActivityInfo> activityIndex = new ConcurrentHashMap<>();
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ExecutorService executor = Executors.newFixedThreadPool(2, r -> {
        Thread t = new Thread(r, "mios-launcher-icons");
        t.setPriority(Thread.NORM_PRIORITY);
        return t;
    });
    private volatile boolean shutDown = false;

    public LauncherIcons(Context context) {
        this.appContext = context.getApplicationContext();
        this.launcherApps = (LauncherApps) appContext.getSystemService(Context.LAUNCHER_APPS_SERVICE);
        this.densityDpi = appContext.getResources().getDisplayMetrics().densityDpi;
    }

    public static Drawable glyph(Glyph kind, int color) {
        return new GlyphDrawable(kind, color);
    }

    /** Bind an icon asynchronously into {@code target}, avoiding stale flicker across recycling/filtering. */
    public void bindIcon(ImageView target, LauncherAppEntry entry, Drawable fallbackGlyph) {
        if (target == null || entry == null) return;
        target.setTag(entry.componentKey);
        if (entry.isSynthetic) {
            target.setImageDrawable(appContext.getDrawable(R.mipmap.ic_launcher_round));
            return;
        }
        Drawable cached = cache.get(entry.componentKey);
        if (cached != null) {
            target.setImageDrawable(cached);
            return;
        }
        target.setImageDrawable(fallbackGlyph);
        if (shutDown || launcherApps == null) return;
        final String key = entry.componentKey;
        final String pkg = entry.packageName;
        final String cls = entry.className;
        executor.execute(() -> {
            if (shutDown) return;
            Drawable loaded = loadFromLauncherApps(pkg, cls);
            if (loaded != null) {
                cache.put(key, loaded);
                mainHandler.post(() -> {
                    if (!shutDown && key.equals(target.getTag())) {
                        target.setImageDrawable(loaded);
                    }
                });
            }
        });
    }

    /** Index already-queried {@link LauncherActivityInfo} entries to avoid extra Binder IPCs per icon. */
    public void primeCatalog(List<LauncherActivityInfo> infos) {
        activityIndex.clear();
        if (infos == null) return;
        for (LauncherActivityInfo info : infos) {
            if (info != null && info.getComponentName() != null) {
                String key = LauncherAppEntry.makeKey(
                        info.getComponentName().getPackageName(),
                        info.getComponentName().getClassName());
                activityIndex.put(key, info);
            }
        }
    }

    public void evictPackage(String packageName) {
        if (packageName == null || packageName.isEmpty()) return;
        String prefix = packageName + "/";
        for (String key : cache.snapshot().keySet()) {
            if (key.startsWith(prefix)) {
                cache.remove(key);
            }
        }
        for (String key : activityIndex.keySet()) {
            if (key.startsWith(prefix)) {
                activityIndex.remove(key);
            }
        }
    }

    public void clearCache() {
        cache.evictAll();
    }

    public void shutdown() {
        shutDown = true;
        executor.shutdownNow();
        mainHandler.removeCallbacksAndMessages(null);
        activityIndex.clear();
        cache.evictAll();
    }

    private Drawable loadFromLauncherApps(String pkg, String cls) {
        try {
            String key = LauncherAppEntry.makeKey(pkg, cls);
            LauncherActivityInfo indexed = activityIndex.get(key);
            if (indexed != null) {
                return indexed.getBadgedIcon(densityDpi);
            }
            List<LauncherActivityInfo> list = launcherApps.getActivityList(pkg, Process.myUserHandle());
            for (LauncherActivityInfo info : list) {
                if (info.getComponentName() != null
                        && cls.equals(info.getComponentName().getClassName())) {
                    return info.getBadgedIcon(densityDpi);
                }
            }
            if (!list.isEmpty()) {
                return list.get(0).getBadgedIcon(densityDpi);
            }
        } catch (RuntimeException ignored) {
            // Package may have just been removed or suspended.
        }
        return null;
    }

    static Drawable battery(int percent, boolean charging, int color) {
        GlyphDrawable icon = new GlyphDrawable(charging ? Glyph.BATTERY_CHARGING : Glyph.BATTERY, color);
        icon.batteryFraction = Math.max(0, Math.min(percent, 100)) / 100f;
        return icon;
    }

    private static final class GlyphDrawable extends Drawable {
        private final Glyph glyph;
        private float batteryFraction;
        private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path path = new Path();
        private final RectF box = new RectF();

        GlyphDrawable(Glyph glyph, int color) {
            this.glyph = glyph;
            stroke.setColor(color);
            stroke.setStyle(Paint.Style.STROKE);
            stroke.setStrokeCap(Paint.Cap.ROUND);
            stroke.setStrokeJoin(Paint.Join.ROUND);
            fill.setColor(color);
            fill.setStyle(Paint.Style.FILL);
        }

        @Override
        public void draw(Canvas canvas) {
            Rect b = getBounds();
            if (b.isEmpty()) return;
            float size = Math.min(b.width(), b.height());
            float cx = b.exactCenterX();
            float cy = b.exactCenterY();
            float r = size * 0.42f;
            float sw = Math.max(1.8f, size * 0.088f);
            stroke.setStrokeWidth(sw);
            path.reset();

            switch (glyph) {
                case DRAWER_GRID: {
                    float side = r * 1.45f;
                    box.set(cx-side/2, cy-side/2, cx+side/2, cy+side/2);
                    canvas.drawRect(box, stroke);
                    for (int i=-1; i<=1; i++) {
                        canvas.drawLine(cx-side/2, cy+i*side/4, cx+side/2, cy+i*side/4, stroke);
                        canvas.drawLine(cx+i*side/4, cy-side/2, cx+i*side/4, cy+side/2, stroke);
                    }
                    break;
                }
                case BATTERY:
                case BATTERY_CHARGING:
                    box.set(cx-r*.83f, cy-r*.45f, cx+r*.59f, cy+r*.45f);
                    canvas.drawRoundRect(box, r*.13f, r*.13f, stroke);
                    canvas.drawLine(cx+r*.83f, cy-r*.17f, cx+r*.83f, cy+r*.17f, stroke);
                    if (glyph == Glyph.BATTERY_CHARGING) {
                        path.moveTo(cx-r*.05f, cy-r*.32f);
                        path.lineTo(cx-r*.27f, cy);
                        path.lineTo(cx+r*.08f, cy);
                        path.lineTo(cx-r*.06f, cy+r*.3f);
                        canvas.drawPath(path, stroke);
                    } else if (batteryFraction > 0f) {
                        float left = cx-r*.58f;
                        canvas.drawRect(left, cy-r*.21f, left + r*.92f * batteryFraction,
                                cy+r*.21f, fill);
                    }
                    break;
                case BELL:
                    canvas.drawArc(cx-r*.56f, cy-r*.7f, cx+r*.56f, cy+r*.45f, 180, 180, false, stroke);
                    canvas.drawLine(cx-r*.56f, cy-r*.12f, cx-r*.67f, cy+r*.45f, stroke);
                    canvas.drawLine(cx+r*.56f, cy-r*.12f, cx+r*.67f, cy+r*.45f, stroke);
                    canvas.drawLine(cx-r*.67f, cy+r*.45f, cx+r*.67f, cy+r*.45f, stroke);
                    canvas.drawCircle(cx, cy+r*.68f, r*.09f, fill);
                    break;
                case POWER:
                    canvas.drawArc(cx-r*.64f, cy-r*.59f, cx+r*.64f, cy+r*.69f, -50, 280, false, stroke);
                    canvas.drawLine(cx, cy-r*.78f, cx, cy+r*.06f, stroke);
                    break;
                case AI:
                    path.moveTo(cx, cy-r*.82f);
                    path.lineTo(cx+r*.25f, cy-r*.25f);
                    path.lineTo(cx+r*.82f, cy);
                    path.lineTo(cx+r*.25f, cy+r*.25f);
                    path.lineTo(cx, cy+r*.82f);
                    path.lineTo(cx-r*.25f, cy+r*.25f);
                    path.lineTo(cx-r*.82f, cy);
                    path.lineTo(cx-r*.25f, cy-r*.25f);
                    path.close();
                    canvas.drawPath(path, stroke);
                    break;
                case FILES:
                    path.moveTo(cx-r*.8f, cy+r*.56f);
                    path.lineTo(cx-r*.8f, cy-r*.55f);
                    path.lineTo(cx-r*.15f, cy-r*.55f);
                    path.lineTo(cx+r*.07f, cy-r*.3f);
                    path.lineTo(cx+r*.8f, cy-r*.3f);
                    path.lineTo(cx+r*.8f, cy+r*.56f);
                    path.close();
                    canvas.drawPath(path, stroke);
                    break;
                case SOFTWARE:
                    canvas.drawArc(cx-r*.32f, cy-r*.66f, cx+r*.32f, cy-r*.12f, 180, 180, false, stroke);
                    box.set(cx-r*.62f, cy-r*.33f, cx+r*.62f, cy+r*.67f);
                    canvas.drawRoundRect(box, r*.12f, r*.12f, stroke);
                    break;
                case SEARCH:
                    canvas.drawCircle(cx - r * 0.14f, cy - r * 0.14f, r * 0.56f, stroke);
                    canvas.drawLine(cx + r * 0.28f, cy + r * 0.28f, cx + r * 0.72f, cy + r * 0.72f, stroke);
                    break;
                case TERMINAL:
                    box.set(cx - r * 0.80f, cy - r * 0.64f, cx + r * 0.80f, cy + r * 0.64f);
                    canvas.drawRoundRect(box, r * 0.24f, r * 0.24f, stroke);
                    path.moveTo(cx - r * 0.42f, cy - r * 0.24f);
                    path.lineTo(cx - r * 0.12f, cy);
                    path.lineTo(cx - r * 0.42f, cy + r * 0.24f);
                    canvas.drawPath(path, stroke);
                    canvas.drawLine(cx + r * 0.04f, cy + r * 0.24f, cx + r * 0.42f, cy + r * 0.24f, stroke);
                    break;
                case PORTAL:
                    // MiOS core: rounded squircle diamond ring + inner core dot
                    for (int i = 0; i < 6; i++) {
                        double a = Math.toRadians(i * 60.0 - 90.0);
                        float px = cx + (float) Math.cos(a) * r * 0.78f;
                        float py = cy + (float) Math.sin(a) * r * 0.78f;
                        if (i == 0) path.moveTo(px, py);
                        else path.lineTo(px, py);
                    }
                    path.close();
                    canvas.drawPath(path, stroke);
                    canvas.drawCircle(cx, cy, r * 0.24f, fill);
                    break;
                case TAILSCALE: {
                    float step = r * 0.56f;
                    float dotR = Math.max(1.5f, size * 0.068f);
                    int oldAlpha = fill.getAlpha();
                    for (int row = -1; row <= 1; row++) {
                        for (int col = -1; col <= 1; col++) {
                            boolean activeNode = (row == 0) || (col == 0 && row == 1);
                            fill.setAlpha(activeNode ? oldAlpha : Math.max(55, oldAlpha / 3));
                            canvas.drawCircle(cx + col * step, cy + row * step, dotR, fill);
                        }
                    }
                    fill.setAlpha(oldAlpha);
                    break;
                }
                case VPN_SHIELD:
                    path.moveTo(cx, cy - r * 0.80f);
                    path.lineTo(cx + r * 0.66f, cy - r * 0.46f);
                    path.lineTo(cx + r * 0.58f, cy + r * 0.16f);
                    path.cubicTo(cx + r * 0.46f, cy + r * 0.56f, cx + r * 0.20f, cy + r * 0.76f, cx, cy + r * 0.84f);
                    path.cubicTo(cx - r * 0.20f, cy + r * 0.76f, cx - r * 0.46f, cy + r * 0.56f, cx - r * 0.58f, cy + r * 0.16f);
                    path.lineTo(cx - r * 0.66f, cy - r * 0.46f);
                    path.close();
                    canvas.drawPath(path, stroke);
                    path.reset();
                    path.moveTo(cx - r * 0.24f, cy + r * 0.02f);
                    path.lineTo(cx - r * 0.04f, cy + r * 0.22f);
                    path.lineTo(cx + r * 0.30f, cy - r * 0.16f);
                    canvas.drawPath(path, stroke);
                    break;
                case WIFI:
                    box.set(cx - r * 0.84f, cy - r * 0.42f, cx + r * 0.84f, cy + r * 1.18f);
                    canvas.drawArc(box, 225f, 90f, false, stroke);
                    box.set(cx - r * 0.52f, cy - r * 0.06f, cx + r * 0.52f, cy + r * 0.94f);
                    canvas.drawArc(box, 225f, 90f, false, stroke);
                    canvas.drawCircle(cx, cy + r * 0.46f, sw * 0.8f, fill);
                    break;
                case CELL:
                    canvas.drawLine(cx - r * 0.54f, cy + r * 0.54f, cx - r * 0.54f, cy + r * 0.26f, stroke);
                    canvas.drawLine(cx - r * 0.18f, cy + r * 0.54f, cx - r * 0.18f, cy - r * 0.02f, stroke);
                    canvas.drawLine(cx + r * 0.18f, cy + r * 0.54f, cx + r * 0.18f, cy - r * 0.30f, stroke);
                    canvas.drawLine(cx + r * 0.54f, cy + r * 0.54f, cx + r * 0.54f, cy - r * 0.58f, stroke);
                    break;
                case OFFLINE:
                    canvas.drawCircle(cx, cy, r * 0.68f, stroke);
                    canvas.drawLine(cx - r * 0.46f, cy - r * 0.46f, cx + r * 0.46f, cy + r * 0.46f, stroke);
                    break;
                case PIN:
                    canvas.drawCircle(cx, cy - r * 0.26f, r * 0.38f, stroke);
                    canvas.drawLine(cx, cy + r * 0.12f, cx, cy + r * 0.78f, stroke);
                    break;
                case INFO:
                    canvas.drawCircle(cx, cy, r * 0.72f, stroke);
                    canvas.drawCircle(cx, cy - r * 0.32f, sw * 0.7f, fill);
                    canvas.drawLine(cx, cy - r * 0.04f, cx, cy + r * 0.42f, stroke);
                    break;
                case SLIDERS:
                    float y1 = cy - r * 0.44f, y2 = cy, y3 = cy + r * 0.44f;
                    canvas.drawLine(cx - r * 0.70f, y1, cx + r * 0.70f, y1, stroke);
                    canvas.drawLine(cx - r * 0.70f, y2, cx + r * 0.70f, y2, stroke);
                    canvas.drawLine(cx - r * 0.70f, y3, cx + r * 0.70f, y3, stroke);
                    canvas.drawCircle(cx - r * 0.24f, y1, sw * 1.1f, fill);
                    canvas.drawCircle(cx + r * 0.28f, y2, sw * 1.1f, fill);
                    canvas.drawCircle(cx - r * 0.08f, y3, sw * 1.1f, fill);
                    break;
                case HOME_OS:
                    path.moveTo(cx - r * 0.72f, cy - r * 0.02f);
                    path.lineTo(cx, cy - r * 0.70f);
                    path.lineTo(cx + r * 0.72f, cy - r * 0.02f);
                    canvas.drawPath(path, stroke);
                    path.reset();
                    path.moveTo(cx - r * 0.50f, cy - r * 0.08f);
                    path.lineTo(cx - r * 0.50f, cy + r * 0.66f);
                    path.lineTo(cx + r * 0.50f, cy + r * 0.66f);
                    path.lineTo(cx + r * 0.50f, cy - r * 0.08f);
                    canvas.drawPath(path, stroke);
                    break;
                case SUN:
                    canvas.drawCircle(cx, cy, r * 0.36f, stroke);
                    for (int i = 0; i < 8; i++) {
                        double a = Math.toRadians(i * 45.0);
                        canvas.drawLine(
                                cx + (float) Math.cos(a) * r * 0.56f,
                                cy + (float) Math.sin(a) * r * 0.56f,
                                cx + (float) Math.cos(a) * r * 0.80f,
                                cy + (float) Math.sin(a) * r * 0.80f, stroke);
                    }
                    break;
                case MOON:
                    box.set(cx - r * 0.64f, cy - r * 0.64f, cx + r * 0.64f, cy + r * 0.64f);
                    canvas.drawArc(box, 35f, 255f, false, stroke);
                    path.moveTo(cx + r * 0.24f, cy - r * 0.58f);
                    path.quadTo(cx - r * 0.20f, cy, cx + r * 0.52f, cy + r * 0.38f);
                    canvas.drawPath(path, stroke);
                    break;
                case CLOSE:
                    canvas.drawLine(cx - r * 0.50f, cy - r * 0.50f, cx + r * 0.50f, cy + r * 0.50f, stroke);
                    canvas.drawLine(cx + r * 0.50f, cy - r * 0.50f, cx - r * 0.50f, cy + r * 0.50f, stroke);
                    break;
                case CHEVRON_DOWN:
                    path.moveTo(cx - r * 0.52f, cy - r * 0.22f);
                    path.lineTo(cx, cy + r * 0.30f);
                    path.lineTo(cx + r * 0.52f, cy - r * 0.22f);
                    canvas.drawPath(path, stroke);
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
