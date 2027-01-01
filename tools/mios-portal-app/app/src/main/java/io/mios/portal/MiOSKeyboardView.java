package io.mios.portal;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.os.Handler;
import android.os.Looper;
import android.util.SparseArray;
import android.view.HapticFeedbackConstants;
import android.view.accessibility.AccessibilityManager;
import android.view.MotionEvent;
import android.view.KeyEvent;
import android.view.View;

import java.util.ArrayList;
import java.util.List;

/**
 * The MiOS on-screen keyboard as an Android view: the phone ("compact") layout of the shared dock / login OSK
 * ({@code usr/share/mios/quickshell/KeyboardLayout.qml}) with the same rows, keys, flex widths, symbol layer and
 * sticky modifiers, drawn in the MiOS glass key style (outline-tinted keys, accent when active, rounded by
 * {@code Glass.cornerFor}). Multi-touch: a thumb can hold a modifier while the other taps keys.
 */
public final class MiOSKeyboardView extends View {

    /** Key actions understood by {@link Listener}. */
    public interface Listener {
        void onText(String text);
        void onSwipeWord(String word);
        void onSpecial(String xkbKey);
        void onBackspace();
        void onEnter();
    }

    static final class Key {
        final String label;
        final String key;
        final float flex;
        final boolean modifier;
        final RectF rect = new RectF();
        final Path contour = new Path();

        Key(String label, String key, float flex, boolean modifier) {
            this.label = label;
            this.key = key;
            this.flex = flex;
            this.modifier = modifier;
        }
    }

    private static final String[] LETTERS_1 = {"q", "w", "e", "r", "t", "y", "u", "i", "o", "p"};
    private static final String[] LETTERS_2 = {"a", "s", "d", "f", "g", "h", "j", "k", "l"};
    private static final String[] LETTERS_3 = {"z", "x", "c", "v", "b", "n", "m"};
    // Symbol layer: every printable character the letter layer lacks, each once. The digits stay on their row and
    // / | - , . on the bottom row, as on the desktop keyboard's compact layout (Kabu, Dec 22: no repeated keys).
    private static final String[] SYMBOLS_1 = {"!", "@", "#", "$", "%", "^", "&", "*", "(", ")"};
    private static final String[] SYMBOLS_2 = {"`", "~", "_", "=", "+", "[", "]", "{", "}"};
    private static final String[] SYMBOLS_3 = {"\\", ";", ":", "'", "\"", "<", ">", "?"};
    private static final String[][] NUMBER_ROW = {
            {"1", "!"}, {"2", "@"}, {"3", "#"}, {"4", "$"}, {"5", "%"},
            {"6", "^"}, {"7", "&"}, {"8", "*"}, {"9", "("}, {"0", ")"}};

    private final Path swipePath = new Path();
    private final Paint swipePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final StringBuilder swipeLetters = new StringBuilder();
    private final AccessibilityManager accessibility;
    private boolean swipeEnabled, swipeMoved, swipeInvalid;
    private int swipePointer = -1, suppressTapPointer = -1;
    private float swipeX, swipeY;
    private long swipeStarted;

    private final Paint keyPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint linePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Typeface keyMedium = keyTypeface(500, Typeface.NORMAL);
    private final Typeface keyDemibold = keyTypeface(600, Typeface.BOLD);
    private static Typeface keyTypeface(int weight, int fallbackStyle) {
        return android.os.Build.VERSION.SDK_INT >= 28
                ? Typeface.create(Typeface.MONOSPACE, weight, false)
                : Typeface.create(Typeface.MONOSPACE, fallbackStyle);
    }

    private MiOSGlassDrawable panelGlass;
    private final List<List<Key>> rows = new ArrayList<>();
    private final SparseArray<Key> pointers = new SparseArray<>();
    private final Handler handler = new Handler(Looper.getMainLooper());

    private MiOSThemeTokens tokens;
    private Listener listener;
    private boolean terminalPortalKey;

    void setTerminalPortalKey(boolean enabled) {
        if (terminalPortalKey == enabled) return;
        terminalPortalKey = enabled;
        pointers.clear();
        repeating = null;
        handler.removeCallbacks(repeatRunnable);
        rebuild();
    }

    boolean shift, caps, ctrl, alt, superKey, symbols;
    private long lastShiftTapMs;
    private Key repeating;
    private int remoteRow = 2, remoteColumn = 0;

    private final Runnable repeatRunnable = new Runnable() {
        @Override
        public void run() {
            if (repeating == null) return;
            fire(repeating);
            handler.postDelayed(this, 50);
        }
    };

    public MiOSKeyboardView(Context ctx, MiOSThemeTokens tokens) {
        super(ctx);
        accessibility = ctx.getSystemService(AccessibilityManager.class);
        swipePaint.setStyle(Paint.Style.STROKE);
        swipePaint.setStrokeCap(Paint.Cap.ROUND);
        swipePaint.setStrokeJoin(Paint.Join.ROUND);
        setTokens(tokens);
        textPaint.setTextAlign(Paint.Align.CENTER);
        linePaint.setStyle(Paint.Style.STROKE);
        rebuild();
    }

    public void setListener(Listener l) {
        listener = l;
    }

    public void setTokens(MiOSThemeTokens t) {
        tokens = t;
        panelGlass = MiOSGlassDrawable.pill(t, MiOSGlassDrawable.Variant.KEYBOARD);
        requestLayout();
        layoutKeys(getWidth(), getHeight());
        invalidate();
    }

    void setSwipeEnabled(boolean enabled) {
        swipeEnabled = enabled;
        cancelSwipe(true);
        invalidate();
    }

    /** Ctrl/Alt/Super chords the next key; they release after it (as the desktop OSK's sticky modifiers). */
    int metaState() {
        int m = 0;
        if (ctrl) m |= android.view.KeyEvent.META_CTRL_ON | android.view.KeyEvent.META_CTRL_LEFT_ON;
        if (alt) m |= android.view.KeyEvent.META_ALT_ON | android.view.KeyEvent.META_ALT_LEFT_ON;
        if (superKey) m |= android.view.KeyEvent.META_META_ON | android.view.KeyEvent.META_META_LEFT_ON;
        if (shift || caps) m |= android.view.KeyEvent.META_SHIFT_ON | android.view.KeyEvent.META_SHIFT_LEFT_ON;
        return m;
    }

    void releaseOneShotModifiers() {
        boolean changed = shift || ctrl || alt || superKey;
        shift = false;
        ctrl = false;
        alt = false;
        superKey = false;
        if (changed) rebuild();
    }

    private boolean upper() {
        return shift || caps;
    }

    private void rebuild() {
        rows.clear();
        // Row 0: Esc Tab Ctrl Alt Super ← ↑ ↓ →   (compact: | / - live on the bottom row)
        List<Key> r0 = new ArrayList<>();
        r0.add(new Key("Esc", "Escape", 1.18f, true));
        r0.add(new Key("Tab", "Tab", 1.16f, true));
        r0.add(new Key("Ctrl", "Control_L", 1.4f, true));
        r0.add(new Key("Alt", "Alt_L", 1.14f, true));
        r0.add(new Key("Super", "Super_L", 1.65f, true));
        r0.add(new Key("\u2190", "Left", 0.9f, true));
        r0.add(new Key("\u2191", "Up", 0.9f, true));
        r0.add(new Key("\u2193", "Down", 0.9f, true));
        r0.add(new Key("\u2192", "Right", 0.9f, true));
        if (terminalPortalKey) {
            r0.add(new Key(getResources().getString(R.string.keyboard_portal_key),
                    "TerminalPortal", 1.78f, true));
        }
        rows.add(r0);
        // Row 1: digits; Shift shows their symbols, except on the symbol layer (which already shows them below)
        List<Key> r1 = new ArrayList<>();
        for (String[] k : NUMBER_ROW) {
            String t = shift && !symbols ? k[1] : k[0];
            r1.add(new Key(t, t, 1f, false));
        }
        rows.add(r1);
        rows.add(letterRow(symbols ? SYMBOLS_1 : LETTERS_1));
        rows.add(letterRow(symbols ? SYMBOLS_2 : LETTERS_2));
        // Row 4: Shift, letters, Backspace
        List<Key> r4 = new ArrayList<>();
        r4.add(new Key(caps ? "\u21EA" : "\u21E7", "Shift_L", 1.6f, true));
        r4.addAll(letterRow(symbols ? SYMBOLS_3 : LETTERS_3));
        r4.add(new Key("\u232B", "BackSpace", 1.6f, true));
        rows.add(r4);
        // Row 5: ?123 / | - space , . Enter
        List<Key> r5 = new ArrayList<>();
        r5.add(new Key(symbols ? "ABC" : "?123", "symbols_toggle", 1.5f, true));
        r5.add(new Key("/", "/", 1f, false));
        r5.add(new Key("|", "|", 1f, false));
        r5.add(new Key("-", "-", 1f, false));
        r5.add(new Key("MiOS", "space", 2.9f, false));
        r5.add(new Key(",", ",", 1f, false));
        r5.add(new Key(".", ".", 1f, false));
        r5.add(new Key("\u23CE", "Return", 1.6f, true));
        rows.add(r5);
        remoteRow = MiOSKeyboardNavigation.step(remoteRow, 0, rows.size());
        remoteColumn = MiOSKeyboardNavigation.step(remoteColumn, 0, rows.get(remoteRow).size());
        layoutKeys(getWidth(), getHeight());
        invalidate();
    }

    private List<Key> letterRow(String[] chars) {
        List<Key> row = new ArrayList<>();
        for (String c : chars) {
            String t = !symbols && upper() ? c.toUpperCase() : c;
            row.add(new Key(t, t, 1f, false));
        }
        return row;
    }

    private float gap() {
        return Math.max(1f, tokens.insetPx / 2f);
    }

    private int rowHeight() {
        return Math.round(tokens.dp(44f));
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        int w = MeasureSpec.getSize(widthMeasureSpec);
        float g = gap();
        int pad = Math.round(tokens.insetPx);
        int h = Math.round(rows.size() * rowHeight() + (rows.size() - 1) * g + pad * 2);
        setMeasuredDimension(w, h);
    }

    @Override
    protected void onSizeChanged(int w, int h, int ow, int oh) {
        layoutKeys(w, h);
    }

    private void layoutKeys(int w, int h) {
        if (w <= 0 || h <= 0) return;
        float g = gap();
        float pad = tokens.insetPx;
        panelGlass.setBounds(0, 0, w, h);
        float rowH = (h - pad * 2 - (rows.size() - 1) * g) / rows.size();
        float y = pad;
        for (List<Key> row : rows) {
            float units = 0f;
            for (Key k : row) units += k.flex;
            float span = Math.max(0f, w - pad * 2 - (row.size() - 1) * g);
            float unit = span / Math.max(1f, units);
            float start = 0f;
            float x0 = pad;
            for (int i = 0; i < row.size(); i++) {
                Key k = row.get(i);
                float left = x0 + Math.round(start * unit) + i * g;
                float right = x0 + Math.round((start + k.flex) * unit) + i * g;
                k.rect.set(left, y, right, y + rowH);
                float r = MiOSKeyboardGlass.keyRadius(k.rect.width(), k.rect.height(), tokens.cornerRadiusPx);
                MiOSGlassDrawable.buildContour(k.contour, k.rect, r, tokens.cornerPower);
                start += k.flex;
            }
            y += rowH + g;
        }
    }

    private boolean isActive(Key k) {
        switch (k.key) {
            case "Shift_L": return shift || caps;
            case "Control_L": return ctrl;
            case "Alt_L": return alt;
            case "Super_L": return superKey;
            case "symbols_toggle": return symbols;
            default: return false;
        }
    }

    private boolean isHeld(Key k) {
        for (int i = 0; i < pointers.size(); i++) {
            if (pointers.valueAt(i) == k) return true;
        }
        return false;
    }

    static boolean isRemoteNavigationKey(int code) {
        return code == KeyEvent.KEYCODE_DPAD_LEFT || code == KeyEvent.KEYCODE_DPAD_RIGHT
                || code == KeyEvent.KEYCODE_DPAD_UP || code == KeyEvent.KEYCODE_DPAD_DOWN
                || code == KeyEvent.KEYCODE_DPAD_CENTER || code == KeyEvent.KEYCODE_BUTTON_A;
    }

    boolean handleRemoteKeyDown(int code, int repeat) {
        if (!BuildConfig.MIOS_TV_BROWSER || rows.isEmpty() || !isRemoteNavigationKey(code)) return false;
        if (code == KeyEvent.KEYCODE_DPAD_CENTER || code == KeyEvent.KEYCODE_BUTTON_A) {
            if (repeat == 0) fire(rows.get(remoteRow).get(remoteColumn));
        } else if (code == KeyEvent.KEYCODE_DPAD_LEFT || code == KeyEvent.KEYCODE_DPAD_RIGHT) {
            remoteColumn = MiOSKeyboardNavigation.step(remoteColumn,
                    code == KeyEvent.KEYCODE_DPAD_LEFT ? -1 : 1, rows.get(remoteRow).size());
        } else {
            int next = MiOSKeyboardNavigation.step(remoteRow,
                    code == KeyEvent.KEYCODE_DPAD_UP ? -1 : 1, rows.size());
            if (next != remoteRow) {
                float center = rows.get(remoteRow).get(remoteColumn).rect.centerX();
                List<Key> keys = rows.get(next);
                float[] centers = new float[keys.size()];
                for (int i = 0; i < keys.size(); i++) centers[i] = keys.get(i).rect.centerX();
                remoteColumn = MiOSKeyboardNavigation.closest(center, centers);
                remoteRow = next;
            }
        }
        invalidate();
        return true;
    }

    @Override
    protected void onDraw(Canvas canvas) {
        if (tokens == null) return;
        panelGlass.draw(canvas);
        linePaint.setStrokeWidth(Math.max(1f, tokens.hairlinePx));

        for (List<Key> row : rows) {
            for (Key k : row) {
                if (k.rect.isEmpty()) continue;
                boolean active = isActive(k);
                boolean held = isHeld(k);
                // Android Portal's accent maps to the palette cursor; its panel maps to desktop accent.
                int accent = "symbols_toggle".equals(k.key) ? tokens.accent : tokens.panel;
                int fill = MiOSKeyboardGlass.keyFill(tokens.textPrimary, held ? tokens.panel : accent,
                        tokens.outlinePct, tokens.keyboardSelectionPct, k.modifier, held || active);
                if (tokens.reducedTransparency || !tokens.keyboardAcrylic) {
                    fill = MiOSGlassGeometry.compositeOver(tokens.keyboardBg, fill);
                }
                keyPaint.setColor(fill);
                canvas.drawPath(k.contour, keyPaint);
                // Idle desktop keys have no hairline; reserve outlines for active/held keys.
                if (held || active) {
                    linePaint.setColor(active ? accent
                            : MiOSGlassGeometry.withAlpha(tokens.subtle, tokens.outlinePct / 100f));
                    canvas.drawPath(k.contour, linePaint);
                }

                if (BuildConfig.MIOS_TV_BROWSER && k == rows.get(remoteRow).get(remoteColumn)) {
                    linePaint.setColor(tokens.accent);
                    linePaint.setStrokeWidth(Math.max(tokens.dp(2f), tokens.focusWidthPx));
                    canvas.drawPath(k.contour, linePaint);
                    linePaint.setStrokeWidth(Math.max(1f, tokens.hairlinePx));
                }

                String label = k.label;
                float factor = label.length() > 1 ? 0.33f : 0.46f;
                float size = Math.max(tokens.dp(10f), Math.min(tokens.dp(21f),
                        Math.min(k.rect.height() * factor, k.rect.width() * 0.62f)));
                textPaint.setTextSize(size);
                textPaint.setTypeface(k.modifier || active ? keyDemibold : keyMedium);
                textPaint.setColor(tokens.textPrimary);
                textPaint.setTextScaleX(1f);
                float textWidth = textPaint.measureText(label);
                if (textWidth > 0f) {
                    textPaint.setTextScaleX(Math.min(1f,
                            Math.max(1f, k.rect.width() - tokens.dp(2f)) / textWidth));
                }
                Paint.FontMetrics fm = textPaint.getFontMetrics();
                float ty = k.rect.centerY() - (fm.ascent + fm.descent) / 2f;
                canvas.drawText(label, k.rect.centerX(), ty, textPaint);
            }
        }
        if (swipeMoved && !swipeInvalid) {
            swipePaint.setColor(MiOSGlassGeometry.withAlpha(tokens.accent, 0.72f));
            swipePaint.setStrokeWidth(tokens.dp(3f));
            canvas.drawPath(swipePath, swipePaint);
        }
    }

    private static char swipeLetter(Key k) {
        if (k == null || k.modifier || k.key.length() != 1) return 0;
        char c = Character.toLowerCase(k.key.charAt(0));
        return c >= 'a' && c <= 'z' ? c : 0;
    }

    private char swipeLetterAt(float x, float y) {
        for (List<Key> row : rows) {
            for (Key k : row) {
                if (k.rect.contains(x, y)) return swipeLetter(k);
            }
        }
        return 0;
    }

    private boolean canSwipe() {
        return swipeEnabled && !symbols && !ctrl && !alt && !superKey
                && (accessibility == null || !accessibility.isTouchExplorationEnabled());
    }

    private void startSwipe(Key key, int id, MotionEvent event, int index) {
        if (!canSwipe() || swipeLetter(key) == 0) return;
        swipePointer = id;
        swipeX = event.getX(index);
        swipeY = event.getY(index);
        swipeStarted = event.getEventTime();
        swipeLetters.append(swipeLetter(key));
        swipePath.moveTo(swipeX, swipeY);
    }

    private void sampleSwipe(float x, float y) {
        if (x < 0 || x >= getWidth() || y < 0 || y >= getHeight()) swipeInvalid = true;
        char c = swipeLetterAt(x, y);
        int n = swipeLetters.length();
        if (c != 0 && n < 41 && (n == 0 || swipeLetters.charAt(n - 1) != c)) swipeLetters.append(c);
        if (n > 0 && Math.hypot(x - swipeX, y - swipeY) >= tokens.dp(23f)) swipeMoved = true;
        // Bound the tracked gesture; an abandoned finger cannot accumulate an unlimited trail.
        if (!swipeInvalid && n < 41) swipePath.lineTo(x, y);
    }

    private void cancelSwipe(boolean suppressTap) {
        if (suppressTap && swipeMoved && swipePointer != -1) suppressTapPointer = swipePointer;
        swipePointer = -1;
        swipeMoved = false;
        swipeInvalid = false;
        swipeLetters.setLength(0);
        swipePath.reset();
    }

    private boolean finishSwipe(MotionEvent e, int index) {
        sampleSwipe(e.getX(index), e.getY(index));
        boolean consumed = swipeMoved;
        long elapsed = e.getEventTime() - swipeStarted;
        String word = consumed && !swipeInvalid && canSwipe() && elapsed >= 65 && elapsed <= 2500
                && swipeLetterAt(e.getX(index), e.getY(index)) != 0
                ? MiOSSwipeDecoder.decode(swipeLetters.toString()) : null;
        cancelSwipe(false);
        if (word != null && listener != null) {
            if (caps) word = word.toUpperCase(java.util.Locale.ROOT);
            else if (shift) word = Character.toUpperCase(word.charAt(0)) + word.substring(1);
            listener.onSwipeWord(word);
            releaseOneShotModifiers();
        }
        return consumed;
    }

    private Key hit(float x, float y) {
        Key best = null;
        float bestD = Float.MAX_VALUE;
        for (List<Key> row : rows) {
            for (Key k : row) {
                if (k.rect.contains(x, y)) return k;
                float dx = Math.max(0, Math.max(k.rect.left - x, x - k.rect.right));
                float dy = Math.max(0, Math.max(k.rect.top - y, y - k.rect.bottom));
                float d = dx * dx + dy * dy;
                if (d < bestD) {
                    bestD = d;
                    best = k;
                }
            }
        }
        return best;
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        int idx = e.getActionIndex();
        int id = e.getPointerId(idx);
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                if (e.getActionMasked() == MotionEvent.ACTION_DOWN) {
                    suppressTapPointer = -1;
                    cancelSwipe(false);
                } else {
                    cancelSwipe(true);
                }
                Key k = hit(e.getX(idx), e.getY(idx));
                if (k != null) {
                    pointers.put(id, k);
                    if (e.getActionMasked() == MotionEvent.ACTION_DOWN) startSwipe(k, id, e, idx);
                    performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
                    if ("BackSpace".equals(k.key) || k.key.equals("Left") || k.key.equals("Right")
                            || k.key.equals("Up") || k.key.equals("Down")) {
                        fire(k);
                        repeating = k;
                        handler.removeCallbacks(repeatRunnable);
                        handler.postDelayed(repeatRunnable, 400);
                    }
                    invalidate();
                }
                return true;
            }
            case MotionEvent.ACTION_MOVE: {
                int at = swipePointer < 0 ? -1 : e.findPointerIndex(swipePointer);
                if (at >= 0) {
                    if (e.getEventTime() - swipeStarted > 2500) swipeInvalid = true;
                    for (int h = 0; h < e.getHistorySize(); h++) {
                        sampleSwipe(e.getHistoricalX(at, h), e.getHistoricalY(at, h));
                    }
                    sampleSwipe(e.getX(at), e.getY(at));
                    if (swipeMoved) invalidate();
                }
                return true;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP: {
                Key k = pointers.get(id);
                pointers.remove(id);
                boolean suppress = id == suppressTapPointer || (id == swipePointer && finishSwipe(e, idx));
                if (id == suppressTapPointer) suppressTapPointer = -1;
                if (suppress) {
                    invalidate();
                    return true;
                }
                if (k != null) {
                    if (repeating == k) {
                        repeating = null;
                        handler.removeCallbacks(repeatRunnable);
                    } else {
                        fire(k);
                    }
                }
                invalidate();
                return true;
            }
            case MotionEvent.ACTION_CANCEL:
                pointers.clear();
                cancelSwipe(false);
                suppressTapPointer = -1;
                repeating = null;
                handler.removeCallbacks(repeatRunnable);
                invalidate();
                return true;
            default:
                return true;
        }
    }

    private void fire(Key k) {
        if (listener == null) return;
        switch (k.key) {
            case "Shift_L": {
                long now = android.os.SystemClock.uptimeMillis();
                if (caps) {
                    caps = false;
                    shift = false;
                } else if (shift && now - lastShiftTapMs < 400) {
                    caps = true;
                    shift = false;
                } else {
                    shift = !shift;
                }
                lastShiftTapMs = now;
                rebuild();
                return;
            }
            case "Control_L": ctrl = !ctrl; invalidate(); return;
            case "Alt_L": alt = !alt; invalidate(); return;
            case "Super_L": superKey = !superKey; invalidate(); return;
            case "symbols_toggle": symbols = !symbols; rebuild(); return;
            case "BackSpace": listener.onBackspace(); return;
            case "Return": listener.onEnter(); releaseOneShotModifiers(); return;
            case "space": listener.onText(" "); releaseOneShotModifiers(); return;
            case "TerminalPortal":
                if (terminalPortalKey) listener.onSpecial(k.key);
                return;
            case "Escape": case "Tab": case "Left": case "Right": case "Up": case "Down":
                listener.onSpecial(k.key);
                return;
            default:
                listener.onText(k.label);
                releaseOneShotModifiers();
        }
    }
}
