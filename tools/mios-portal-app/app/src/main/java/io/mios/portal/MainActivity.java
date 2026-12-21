package io.mios.portal;

import android.app.Activity;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.net.http.SslError;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.text.TextUtils;
import android.util.SparseArray;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.SslErrorHandler;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

/**
 * Multi-tab native Android WebView browser for the MiOS Portal with full SSOT-driven
 * day/night theming and live-pixel desktop {@code hyprglass} floating crystal chrome.
 *
 * Layout mirrors the live MiOS desktop (B550 / NanoKVM):
 * - Full-bleed edge-to-edge living wallpaper + WebView layer behind all chrome.
 * - Floating crystal capsule address pill at top (API 33+ AGSL RuntimeShader port of
 *   {@code hyprglass-mios-glass.patch} refracting real blurred pixels behind it).
 * - Compact centered floating capsule dock at bottom with 44dp touch targets.
 * - Zero JS bridge, zero embedded credentials, strict HTTPS exact-origin validation.
 */
public class MainActivity extends Activity implements MiOSGlassLayerDrawable.BackdropProvider {

    private static final String STATE_TABS = "mios_tab_model";
    private static final String STATE_ACTIVE_WEB = "mios_active_webview";
    private static final int MAX_LIVE_WEBVIEWS = 8;
    private static final float BACKDROP_SCALE = 0.25f;

    private PortalPreferences prefs;
    private MiOSThemeTokens tokens;
    private TabModel tabModel;
    private final SparseArray<WebView> webViews = new SparseArray<>();
    private final Handler uiHandler = new Handler(Looper.getMainLooper());

    private FrameLayout root;
    private FrameLayout backdropLayer;
    private MiOSBackdropView backdropView;
    private FrameLayout webContainer;

    private LinearLayout chromeOverlay;
    private LinearLayout topBar;
    private LinearLayout addressPill;
    private ImageView securityIcon;
    private EditText addressField;
    private TextView originBadge;
    private ImageButton reloadStopBtn;
    private ProgressBar progressBar;

    private LinearLayout errorOverlay;
    private LinearLayout errorCard;
    private ImageView errorIcon;
    private TextView errorTitle;
    private TextView errorDetail;
    private TextView errorUrl;
    private TextView retryBtn;
    private TextView editAddrBtn;
    private TextView errorHomeBtn;

    private FrameLayout bottomDockWrap;
    private LinearLayout bottomDock;
    private ImageButton backBtn;
    private ImageButton forwardBtn;
    private ImageButton homeBtn;
    private ImageButton tabsBtn;
    private ImageButton settingsBtn;

    private FrameLayout tabSwitcherOverlay;
    private LinearLayout tabSwitcherCard;
    private LinearLayout tabListContainer;
    private TextView tabSwitcherTitle;
    private TextView tabNewBtn;
    private TextView tabDoneBtn;

    private FrameLayout settingsOverlay;
    private LinearLayout settingsCard;
    private EditText settingsUrlInput;
    private TextView settingsError;
    private TextView themeSystemBtn;
    private TextView themeLightBtn;
    private TextView themeDarkBtn;
    private Switch reducedTransparencySwitch;

    private Bitmap backdropBitmap;
    private Canvas backdropCanvas;
    private boolean captureScheduled = false;
    private float backdropPhase = 0f;
    private boolean resumed = false;

    private boolean addressEditing = false;
    private boolean imeVisible = false;
    private int insetTop = 0;
    private int insetBottom = 0;
    private int insetLeft = 0;
    private int insetRight = 0;
    private OnBackInvokedCallback backCallback;

    private final Runnable captureRunnable = () -> {
        captureScheduled = false;
        captureBackdropNow();
    };

    private final Runnable livingPulseRunnable = new Runnable() {
        @Override
        public void run() {
            if (!resumed || tokens == null || tokens.reducedTransparency) return;
            backdropPhase += 0.08f;
            backdropView.setPhase(backdropPhase);
            scheduleBackdropCapture(0);
            uiHandler.postDelayed(this, 120);
        }
    };

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        prefs = new PortalPreferences(this);
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        tabModel = saved != null
                ? TabModel.deserialize(saved.getString(STATE_TABS), prefs.getPortalHomeUrl())
                : new TabModel();
        if (tabModel.count() == 0) {
            tabModel.createTab(prefs.getPortalHomeUrl(), getString(R.string.new_tab_title), true);
        }

        buildUi();
        applyThemeAndGlass();
        setupInsets();
        registerBackHandler();

        if (saved != null) {
            Bundle webState = saved.getBundle(STATE_ACTIVE_WEB);
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null) {
                WebView wv = ensureWebView(active);
                if (webState != null) {
                    wv.restoreState(webState);
                } else if (!active.url.isEmpty() && active.errorKind == TabModel.ErrorKind.NONE) {
                    navigateTab(active.id, active.url, false);
                }
                showActiveTab();
            }
        } else if (!handleIncomingIntent(getIntent(), true)) {
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null) {
                navigateTab(active.id, prefs.getPortalHomeUrl(), false);
            }
        }
        refreshChrome();
        scheduleBackdropCapture(50);
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
        uiHandler.removeCallbacks(livingPulseRunnable);
        if (!tokens.reducedTransparency) {
            uiHandler.postDelayed(livingPulseRunnable, 120);
        }
    }

    @Override
    protected void onPause() {
        resumed = false;
        uiHandler.removeCallbacks(livingPulseRunnable);
        uiHandler.removeCallbacks(captureRunnable);
        super.onPause();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleIncomingIntent(intent, false);
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        applyThemeAndGlass();
        refreshChrome();
        if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            rebuildTabSwitcherList();
        }
        scheduleBackdropCapture(60);
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        if (tabModel != null) {
            out.putString(STATE_TABS, tabModel.serialize());
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null) {
                WebView wv = webViews.get(active.id);
                if (wv != null) {
                    Bundle webState = new Bundle();
                    wv.saveState(webState);
                    out.putBundle(STATE_ACTIVE_WEB, webState);
                }
            }
        }
    }

    @Override
    protected void onDestroy() {
        uiHandler.removeCallbacksAndMessages(null);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && backCallback != null) {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backCallback);
        }
        for (int i = 0; i < webViews.size(); i++) {
            WebView wv = webViews.valueAt(i);
            if (wv != null) {
                webContainer.removeView(wv);
                wv.destroy();
            }
        }
        webViews.clear();
        if (backdropBitmap != null) {
            backdropBitmap.recycle();
            backdropBitmap = null;
            backdropCanvas = null;
        }
        super.onDestroy();
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_BACK && handleBackPress()) {
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public Bitmap getBackdropBitmap() {
        return backdropBitmap;
    }

    @Override
    public float getBackdropScaleX() {
        if (backdropBitmap == null || backdropLayer.getWidth() <= 0) return BACKDROP_SCALE;
        return (float) backdropBitmap.getWidth() / (float) backdropLayer.getWidth();
    }

    @Override
    public float getBackdropScaleY() {
        if (backdropBitmap == null || backdropLayer.getHeight() <= 0) return BACKDROP_SCALE;
        return (float) backdropBitmap.getHeight() / (float) backdropLayer.getHeight();
    }

    private void scheduleBackdropCapture(long delayMs) {
        if (tokens == null || tokens.reducedTransparency || captureScheduled) return;
        captureScheduled = true;
        uiHandler.postDelayed(captureRunnable, delayMs);
    }

    private void captureBackdropNow() {
        if (tokens == null || tokens.reducedTransparency || backdropLayer == null) return;
        int lw = backdropLayer.getWidth();
        int lh = backdropLayer.getHeight();
        if (lw < 16 || lh < 16) return;

        int bw = Math.max(8, Math.round(lw * BACKDROP_SCALE));
        int bh = Math.max(8, Math.round(lh * BACKDROP_SCALE));
        if (backdropBitmap == null || backdropBitmap.getWidth() != bw || backdropBitmap.getHeight() != bh) {
            if (backdropBitmap != null) backdropBitmap.recycle();
            backdropBitmap = Bitmap.createBitmap(bw, bh, Bitmap.Config.ARGB_8888);
            backdropCanvas = new Canvas(backdropBitmap);
        }

        try {
            backdropCanvas.save();
            backdropCanvas.scale((float) bw / lw, (float) bh / lh);
            backdropLayer.draw(backdropCanvas);
            backdropCanvas.restore();
        } catch (RuntimeException ignored) {
            // Safe fallback if a hardware layer rejects software canvas capture.
        }

        if (addressPill != null) addressPill.invalidate();
        if (bottomDock != null) bottomDock.invalidate();
        if (errorOverlay != null && errorOverlay.getVisibility() == View.VISIBLE) {
            errorCard.invalidate();
        }
        if (tabSwitcherOverlay != null && tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            tabSwitcherCard.invalidate();
        }
        if (settingsOverlay != null && settingsOverlay.getVisibility() == View.VISIBLE) {
            settingsCard.invalidate();
        }
    }

    private void registerBackHandler() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            backCallback = () -> {
                if (!handleBackPress()) {
                    finish();
                }
            };
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, backCallback);
        }
    }

    private boolean handleBackPress() {
        if (settingsOverlay.getVisibility() == View.VISIBLE) {
            hideSettings();
            return true;
        }
        if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            hideTabSwitcher();
            return true;
        }
        if (addressEditing) {
            exitAddressEdit(false);
            return true;
        }
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) {
            WebView wv = webViews.get(active.id);
            if (wv != null && wv.canGoBack()) {
                tabModel.clearError(active.id);
                wv.goBack();
                refreshChrome();
                return true;
            }
        }
        return false;
    }

    private boolean handleIncomingIntent(Intent intent, boolean coldLaunch) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return false;
        }
        Uri data = intent.getData();
        if (data == null) return false;
        String raw = data.toString();
        TabModel.Tab target = coldLaunch
                ? tabModel.getActiveTab()
                : tabModel.createTab(raw, getString(R.string.new_tab_title), true);
        if (target == null) {
            target = tabModel.getActiveTab();
        }
        if (target == null) return false;
        hideTabSwitcher();
        hideSettings();
        navigateTab(target.id, raw, false);
        return true;
    }

    private void buildUi() {
        root = new FrameLayout(this);
        root.setFitsSystemWindows(false);

        // Full-bleed layer behind all floating desktop-style glass chrome
        backdropLayer = new FrameLayout(this);
        backdropView = new MiOSBackdropView(this, tokens);
        webContainer = new FrameLayout(this);
        backdropLayer.addView(backdropView, matchParent());
        backdropLayer.addView(webContainer, matchParent());
        backdropLayer.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            if (r - l != or - ol || b - t != ob - ot) {
                scheduleBackdropCapture(32);
            }
        });
        root.addView(backdropLayer, matchParent());

        // Floating glass chrome overlay spanning full screen over the live backdropLayer
        chromeOverlay = new LinearLayout(this);
        chromeOverlay.setOrientation(LinearLayout.VERTICAL);

        topBar = new LinearLayout(this);
        topBar.setOrientation(LinearLayout.HORIZONTAL);
        topBar.setGravity(Gravity.CENTER_VERTICAL);

        addressPill = new LinearLayout(this);
        addressPill.setOrientation(LinearLayout.HORIZONTAL);
        addressPill.setGravity(Gravity.CENTER_VERTICAL);

        securityIcon = new ImageView(this);
        securityIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        securityIcon.setContentDescription(getString(R.string.badge_https));

        addressField = new EditText(this);
        addressField.setSingleLine(true);
        addressField.setBackgroundColor(Color.TRANSPARENT);
        addressField.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        addressField.setImeOptions(EditorInfo.IME_ACTION_GO);
        addressField.setHint(R.string.address_hint);
        addressField.setEllipsize(TextUtils.TruncateAt.END);
        addressField.setSelectAllOnFocus(true);
        addressField.setOnFocusChangeListener((v, hasFocus) -> {
            if (hasFocus) {
                enterAddressEdit();
            } else if (addressEditing) {
                exitAddressEdit(false);
            }
        });
        addressField.setOnEditorActionListener((v, actionId, event) -> {
            if (actionId == EditorInfo.IME_ACTION_GO
                    || (event != null && event.getKeyCode() == KeyEvent.KEYCODE_ENTER
                    && event.getAction() == KeyEvent.ACTION_DOWN)) {
                submitAddress();
                return true;
            }
            return false;
        });

        originBadge = new TextView(this);
        originBadge.setSingleLine(true);
        originBadge.setTypeface(Typeface.DEFAULT_BOLD);
        originBadge.setGravity(Gravity.CENTER);

        reloadStopBtn = makeIconButton(getString(R.string.action_reload), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t == null) return;
            WebView wv = webViews.get(t.id);
            if (t.isLoading && wv != null) {
                wv.stopLoading();
                t.isLoading = false;
                refreshChrome();
            } else if (t.errorKind != TabModel.ErrorKind.NONE) {
                retryActiveTab();
            } else if (wv != null) {
                wv.reload();
            }
        });

        addressPill.addView(securityIcon);
        addressPill.addView(addressField, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        addressPill.addView(originBadge);
        addressPill.addView(reloadStopBtn);

        topBar.addView(addressPill, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        progressBar = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        progressBar.setMax(100);
        progressBar.setVisibility(View.INVISIBLE);

        // Transparent middle spacer lets touches pass directly through to the full-bleed WebView
        FrameLayout middleHost = new FrameLayout(this);
        middleHost.addView(buildErrorOverlay(), matchParent());

        // Compact centered floating crystal capsule dock (mirrors live B550 dock!)
        bottomDockWrap = new FrameLayout(this);
        bottomDock = new LinearLayout(this);
        bottomDock.setOrientation(LinearLayout.HORIZONTAL);
        bottomDock.setGravity(Gravity.CENTER);

        backBtn = makeIconButton(getString(R.string.action_back), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t == null) return;
            WebView wv = webViews.get(t.id);
            if (wv != null && wv.canGoBack()) {
                tabModel.clearError(t.id);
                wv.goBack();
                refreshChrome();
            }
        });
        forwardBtn = makeIconButton(getString(R.string.action_forward), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t == null) return;
            WebView wv = webViews.get(t.id);
            if (wv != null && wv.canGoForward()) {
                tabModel.clearError(t.id);
                wv.goForward();
                refreshChrome();
            }
        });
        homeBtn = makeIconButton(getString(R.string.action_home), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t != null) {
                navigateTab(t.id, prefs.getPortalHomeUrl(), false);
            }
        });
        tabsBtn = makeIconButton(getString(R.string.action_tabs), v -> showTabSwitcher());
        settingsBtn = makeIconButton(getString(R.string.action_settings), v -> showSettings());

        bottomDock.addView(backBtn);
        bottomDock.addView(forwardBtn);
        bottomDock.addView(homeBtn);
        bottomDock.addView(tabsBtn);
        bottomDock.addView(settingsBtn);

        FrameLayout.LayoutParams dockWrapLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_HORIZONTAL);
        bottomDockWrap.addView(bottomDock, dockWrapLp);

        chromeOverlay.addView(topBar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        chromeOverlay.addView(progressBar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, tokens.dp(2f)));
        chromeOverlay.addView(middleHost, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        chromeOverlay.addView(bottomDockWrap, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        root.addView(chromeOverlay, matchParent());
        root.addView(buildTabSwitcherOverlay(), matchParent());
        root.addView(buildSettingsOverlay(), matchParent());
        setContentView(root);
    }

    private LinearLayout buildErrorOverlay() {
        errorOverlay = new LinearLayout(this);
        errorOverlay.setOrientation(LinearLayout.VERTICAL);
        errorOverlay.setGravity(Gravity.CENTER);
        errorOverlay.setVisibility(View.GONE);
        errorOverlay.setClickable(true);

        errorCard = new LinearLayout(this);
        errorCard.setOrientation(LinearLayout.VERTICAL);
        errorCard.setGravity(Gravity.CENTER_HORIZONTAL);

        errorIcon = new ImageView(this);
        errorIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        errorTitle = new TextView(this);
        errorTitle.setTypeface(Typeface.DEFAULT_BOLD);
        errorTitle.setGravity(Gravity.CENTER);
        errorDetail = new TextView(this);
        errorDetail.setGravity(Gravity.CENTER);
        errorUrl = new TextView(this);
        errorUrl.setGravity(Gravity.CENTER);
        errorUrl.setTypeface(Typeface.MONOSPACE);
        errorUrl.setMaxLines(3);
        errorUrl.setEllipsize(TextUtils.TruncateAt.MIDDLE);

        LinearLayout actions = new LinearLayout(this);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.CENTER);

        retryBtn = makePillButton(getString(R.string.action_retry), v -> retryActiveTab());
        editAddrBtn = makePillButton(getString(R.string.action_edit_address), v -> {
            addressField.requestFocus();
            showKeyboard(addressField);
        });
        errorHomeBtn = makePillButton(getString(R.string.action_home), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t != null) navigateTab(t.id, prefs.getPortalHomeUrl(), false);
        });

        actions.addView(retryBtn);
        actions.addView(editAddrBtn);

        errorCard.addView(errorIcon);
        errorCard.addView(errorTitle);
        errorCard.addView(errorDetail);
        errorCard.addView(errorUrl);
        errorCard.addView(actions);
        errorCard.addView(errorHomeBtn);

        errorOverlay.addView(errorCard, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return errorOverlay;
    }

    private FrameLayout buildTabSwitcherOverlay() {
        tabSwitcherOverlay = new FrameLayout(this);
        tabSwitcherOverlay.setVisibility(View.GONE);
        tabSwitcherOverlay.setClickable(true);
        tabSwitcherOverlay.setOnClickListener(v -> hideTabSwitcher());

        tabSwitcherCard = new LinearLayout(this);
        tabSwitcherCard.setOrientation(LinearLayout.VERTICAL);
        tabSwitcherCard.setClickable(true);

        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        tabSwitcherTitle = new TextView(this);
        tabSwitcherTitle.setTypeface(Typeface.DEFAULT_BOLD);
        tabNewBtn = makePillButton(getString(R.string.action_new_tab), v -> {
            TabModel.Tab created = tabModel.createTab(prefs.getPortalHomeUrl(), getString(R.string.new_tab_title), true);
            if (created != null) {
                hideTabSwitcher();
                navigateTab(created.id, prefs.getPortalHomeUrl(), false);
            }
        });
        tabDoneBtn = makePillButton(getString(R.string.action_done), v -> hideTabSwitcher());

        header.addView(tabSwitcherTitle, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        header.addView(tabNewBtn);
        header.addView(tabDoneBtn);

        ScrollView scroll = new ScrollView(this);
        tabListContainer = new LinearLayout(this);
        tabListContainer.setOrientation(LinearLayout.VERTICAL);
        scroll.addView(tabListContainer, new ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        tabSwitcherCard.addView(header);
        tabSwitcherCard.addView(scroll, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
        tabSwitcherOverlay.addView(tabSwitcherCard, lp);
        return tabSwitcherOverlay;
    }

    private FrameLayout buildSettingsOverlay() {
        settingsOverlay = new FrameLayout(this);
        settingsOverlay.setVisibility(View.GONE);
        settingsOverlay.setClickable(true);
        settingsOverlay.setOnClickListener(v -> hideSettings());

        settingsCard = new LinearLayout(this);
        settingsCard.setOrientation(LinearLayout.VERTICAL);
        settingsCard.setClickable(true);

        TextView title = new TextView(this);
        title.setText(R.string.settings_title);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setTag("settings_title");

        TextView urlLabel = new TextView(this);
        urlLabel.setText(R.string.settings_portal_url_label);
        urlLabel.setTag("settings_label");

        settingsUrlInput = new EditText(this);
        settingsUrlInput.setSingleLine(true);
        settingsUrlInput.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        settingsUrlInput.setHint(R.string.address_hint);

        settingsError = new TextView(this);
        settingsError.setVisibility(View.GONE);

        TextView themeLabel = new TextView(this);
        themeLabel.setText(R.string.settings_theme_label);
        themeLabel.setTag("settings_label");

        LinearLayout themeRow = new LinearLayout(this);
        themeRow.setOrientation(LinearLayout.HORIZONTAL);
        themeSystemBtn = makePillButton(getString(R.string.settings_theme_system), v -> selectThemeMode(PortalPreferences.ThemeMode.SYSTEM));
        themeLightBtn = makePillButton(getString(R.string.settings_theme_light), v -> selectThemeMode(PortalPreferences.ThemeMode.LIGHT));
        themeDarkBtn = makePillButton(getString(R.string.settings_theme_dark), v -> selectThemeMode(PortalPreferences.ThemeMode.DARK));
        themeRow.addView(themeSystemBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        themeRow.addView(themeLightBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        themeRow.addView(themeDarkBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        LinearLayout glassRow = new LinearLayout(this);
        glassRow.setOrientation(LinearLayout.HORIZONTAL);
        glassRow.setGravity(Gravity.CENTER_VERTICAL);
        TextView glassLabel = new TextView(this);
        glassLabel.setText(R.string.settings_reduced_transparency);
        glassLabel.setTag("settings_label");
        reducedTransparencySwitch = new Switch(this);
        reducedTransparencySwitch.setOnCheckedChangeListener((buttonView, isChecked) -> {
            prefs.setReducedTransparency(isChecked);
            tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), isChecked);
            applyThemeAndGlass();
            refreshChrome();
            scheduleBackdropCapture(0);
        });
        glassRow.addView(glassLabel, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        glassRow.addView(reducedTransparencySwitch);

        TextView clearBtn = makePillButton(getString(R.string.settings_clear_data), v -> {
            CookieManager.getInstance().removeAllCookies(null);
            CookieManager.getInstance().flush();
            WebStorage.getInstance().deleteAllData();
            for (int i = 0; i < webViews.size(); i++) {
                WebView wv = webViews.valueAt(i);
                if (wv != null) {
                    wv.clearCache(true);
                    wv.clearHistory();
                }
            }
            Toast.makeText(this, R.string.settings_clear_confirm, Toast.LENGTH_SHORT).show();
        });
        clearBtn.setTag("danger_btn");

        LinearLayout footer = new LinearLayout(this);
        footer.setOrientation(LinearLayout.HORIZONTAL);
        footer.setGravity(Gravity.END);
        TextView cancelBtn = makePillButton(getString(R.string.action_cancel), v -> hideSettings());
        cancelBtn.setTag("cancel_btn");
        TextView saveBtn = makePillButton(getString(R.string.action_save), v -> saveSettings());
        saveBtn.setTag("save_btn");
        footer.addView(cancelBtn);
        footer.addView(saveBtn);

        settingsCard.addView(title);
        settingsCard.addView(urlLabel);
        settingsCard.addView(settingsUrlInput);
        settingsCard.addView(settingsError);
        settingsCard.addView(themeLabel);
        settingsCard.addView(themeRow);
        settingsCard.addView(glassRow);
        settingsCard.addView(clearBtn);
        settingsCard.addView(footer);

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER);
        settingsOverlay.addView(settingsCard, lp);
        return settingsOverlay;
    }

    @SuppressWarnings("deprecation")
    private void applyThemeAndGlass() {
        Window window = getWindow();
        if (window != null) {
            window.setStatusBarColor(Color.TRANSPARENT);
            window.setNavigationBarColor(Color.TRANSPARENT);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                window.setDecorFitsSystemWindows(false);
                WindowInsetsController ctrl = window.getInsetsController();
                if (ctrl != null) {
                    int lightFlags = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                            | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                    ctrl.setSystemBarsAppearance(tokens.isDark ? 0 : lightFlags, lightFlags);
                }
            } else {
                int flags = View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION;
                if (!tokens.isDark) {
                    flags |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        flags |= View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
                    }
                }
                window.getDecorView().setSystemUiVisibility(flags);
            }
            applyWindowBlur(tabSwitcherOverlay.getVisibility() == View.VISIBLE
                    || settingsOverlay.getVisibility() == View.VISIBLE);
        }

        backdropView.applyTokens(tokens);
        int edge = Math.round(tokens.edgeMarginPx);
        int inset = Math.round(tokens.insetPx);
        int touch = tokens.touchTargetPx;
        float capsuleRadius = tokens.dp(999f);

        topBar.setPadding(edge, inset, edge, tokens.dp(4f));
        addressPill.setBackground(new MiOSGlassLayerDrawable(
                addressPill, root, tokens, MiOSGlassDrawable.Variant.STANDARD, capsuleRadius, this));
        addressPill.setPadding(tokens.dp(6f), tokens.dp(2f), tokens.dp(4f), tokens.dp(2f));
        addressPill.setMinimumHeight(Math.max(touch, tokens.fieldHeightPx));

        ViewGroup.LayoutParams secLp = securityIcon.getLayoutParams();
        secLp.width = tokens.dp(36f);
        secLp.height = tokens.dp(36f);
        securityIcon.setLayoutParams(secLp);

        addressField.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        addressField.setTextColor(tokens.textPrimary);
        addressField.setHintTextColor(tokens.textSecondary);
        addressField.setMinimumHeight(tokens.fieldHeightPx);
        addressField.setPadding(tokens.dp(4f), 0, tokens.dp(6f), 0);

        originBadge.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
        originBadge.setPadding(tokens.dp(8f), tokens.dp(3f), tokens.dp(8f), tokens.dp(3f));

        progressBar.getProgressDrawable().setColorFilter(
                tokens.accent, android.graphics.PorterDuff.Mode.SRC_IN);

        // Compact centered floating crystal capsule dock matching live B550 desktop!
        bottomDockWrap.setPadding(edge, tokens.dp(4f), edge, edge);
        bottomDock.setBackground(new MiOSGlassLayerDrawable(
                bottomDock, root, tokens, MiOSGlassDrawable.Variant.STANDARD, capsuleRadius, this));
        bottomDock.setPadding(tokens.dp(8f), tokens.dp(2f), tokens.dp(8f), tokens.dp(2f));
        bottomDock.setMinimumHeight(touch + tokens.dp(4f));

        for (ImageButton btn : new ImageButton[]{reloadStopBtn, backBtn, forwardBtn, homeBtn, tabsBtn, settingsBtn}) {
            btn.setMinimumWidth(touch);
            btn.setMinimumHeight(touch);
            btn.setBackgroundColor(Color.TRANSPARENT);
            if (btn != reloadStopBtn) {
                LinearLayout.LayoutParams blp = new LinearLayout.LayoutParams(touch + tokens.dp(6f), touch);
                blp.setMarginStart(tokens.dp(2f));
                blp.setMarginEnd(tokens.dp(2f));
                btn.setLayoutParams(blp);
            }
        }
        backBtn.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.BACK, tokens.textPrimary));
        forwardBtn.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.FORWARD, tokens.textPrimary));
        homeBtn.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.HOME, tokens.textPrimary));
        settingsBtn.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.SETTINGS, tokens.textPrimary));

        // Recoverable live-glass error card
        errorOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, 0.55f));
        errorOverlay.setPadding(tokens.gapPx, tokens.gapPx, tokens.gapPx, tokens.gapPx);
        errorCard.setBackground(new MiOSGlassLayerDrawable(
                errorCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        errorCard.setPadding(tokens.dp(22f), tokens.dp(22f), tokens.dp(22f), tokens.dp(20f));
        LinearLayout.LayoutParams errIconLp = new LinearLayout.LayoutParams(tokens.dp(48f), tokens.dp(48f));
        errIconLp.bottomMargin = tokens.dp(12f);
        errorIcon.setLayoutParams(errIconLp);
        errorTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsLgSp);
        errorTitle.setTextColor(tokens.textPrimary);
        errorDetail.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        errorDetail.setTextColor(tokens.textSecondary);
        errorDetail.setPadding(0, tokens.dp(8f), 0, tokens.dp(8f));
        errorUrl.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
        errorUrl.setTextColor(tokens.textSecondary);
        errorUrl.setPadding(0, 0, 0, tokens.dp(14f));

        stylePill(retryBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
        stylePill(editAddrBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        stylePill(errorHomeBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        LinearLayout.LayoutParams homeErrLp = (LinearLayout.LayoutParams) errorHomeBtn.getLayoutParams();
        homeErrLp.topMargin = tokens.dp(8f);
        errorHomeBtn.setLayoutParams(homeErrLp);

        // Live-glass tab switcher sheet
        tabSwitcherOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, 0.55f));
        tabSwitcherOverlay.setPadding(edge, tokens.dp(28f), edge, tokens.dp(24f));
        tabSwitcherCard.setBackground(new MiOSGlassLayerDrawable(
                tabSwitcherCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        tabSwitcherCard.setPadding(tokens.dp(16f), tokens.dp(14f), tokens.dp(16f), tokens.dp(14f));
        tabSwitcherTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        tabSwitcherTitle.setTextColor(tokens.textPrimary);
        stylePill(tabNewBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
        stylePill(tabDoneBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);

        // Live-glass settings sheet
        settingsOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, 0.55f));
        settingsOverlay.setPadding(tokens.gapPx, tokens.gapPx, tokens.gapPx, tokens.gapPx);
        settingsCard.setBackground(new MiOSGlassLayerDrawable(
                settingsCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        settingsCard.setPadding(tokens.dp(20f), tokens.dp(18f), tokens.dp(20f), tokens.dp(18f));
        TextView sTitle = settingsCard.findViewWithTag("settings_title");
        sTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        sTitle.setTextColor(tokens.textPrimary);
        sTitle.setPadding(0, 0, 0, tokens.dp(12f));
        for (int i = 0; i < settingsCard.getChildCount(); i++) {
            View child = settingsCard.getChildAt(i);
            if ("settings_label".equals(child.getTag()) && child instanceof TextView) {
                ((TextView) child).setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
                ((TextView) child).setTextColor(tokens.textSecondary);
                child.setPadding(0, tokens.dp(10f), 0, tokens.dp(4f));
            }
        }
        settingsUrlInput.setTextColor(tokens.textPrimary);
        settingsUrlInput.setHintTextColor(tokens.textSecondary);
        settingsUrlInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        settingsUrlInput.setBackground(new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusSmPx, false));
        settingsUrlInput.setPadding(tokens.dp(12f), tokens.dp(10f), tokens.dp(12f), tokens.dp(10f));
        settingsUrlInput.setMinimumHeight(touch);
        settingsError.setTextColor(tokens.error);
        settingsError.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);

        updateThemeButtons();
        View danger = settingsCard.findViewWithTag("danger_btn");
        if (danger instanceof TextView) {
            stylePill((TextView) danger, MiOSGlassDrawable.Variant.DANGER, tokens.error);
            LinearLayout.LayoutParams dlp = (LinearLayout.LayoutParams) danger.getLayoutParams();
            dlp.topMargin = tokens.dp(12f);
            danger.setLayoutParams(dlp);
        }
        View cancel = settingsCard.findViewWithTag("cancel_btn");
        if (cancel instanceof TextView) {
            stylePill((TextView) cancel, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        }
        View save = settingsCard.findViewWithTag("save_btn");
        if (save instanceof TextView) {
            stylePill((TextView) save, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
        }

        // Keep WebView transparent when empty so living wallpaper glows through, tinted otherwise
        webContainer.setBackgroundColor(Color.TRANSPARENT);
    }

    private void stylePill(TextView tv, MiOSGlassDrawable.Variant variant, int textColor) {
        tv.setTextColor(textColor);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        tv.setTypeface(Typeface.DEFAULT_BOLD);
        tv.setGravity(Gravity.CENTER);
        tv.setMinimumHeight(tokens.touchTargetPx);
        tv.setPadding(tokens.dp(14f), tokens.dp(8f), tokens.dp(14f), tokens.dp(8f));
        tv.setBackground(new MiOSGlassDrawable(tokens, variant, tokens.cornerRadiusSmPx, false));
        if (tv.getLayoutParams() instanceof LinearLayout.LayoutParams) {
            LinearLayout.LayoutParams lp = (LinearLayout.LayoutParams) tv.getLayoutParams();
            lp.setMarginStart(tokens.dp(4f));
            lp.setMarginEnd(tokens.dp(4f));
            tv.setLayoutParams(lp);
        }
    }

    @SuppressWarnings("deprecation")
    private void setupInsets() {
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            boolean keyboardOpen;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                android.graphics.Insets sys = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                android.graphics.Insets ime = insets.getInsets(WindowInsets.Type.ime());
                insetTop = sys.top;
                insetLeft = sys.left;
                insetRight = sys.right;
                keyboardOpen = ime.bottom > sys.bottom;
                // Count keyboard inset ONCE: either IME bottom OR system nav bar bottom.
                insetBottom = Math.max(sys.bottom, ime.bottom);
            } else {
                insetTop = insets.getSystemWindowInsetTop();
                insetLeft = insets.getSystemWindowInsetLeft();
                insetRight = insets.getSystemWindowInsetRight();
                insetBottom = insets.getSystemWindowInsetBottom();
                keyboardOpen = insetBottom > tokens.dp(120f);
            }
            chromeOverlay.setPadding(insetLeft, insetTop, insetRight, insetBottom);
            // Resize WebView bottom padding cleanly for keyboard while keeping full-bleed behind floating pills!
            webContainer.setPadding(insetLeft, 0, insetRight, keyboardOpen ? insetBottom : 0);
            if (keyboardOpen != imeVisible) {
                imeVisible = keyboardOpen;
                bottomDockWrap.setVisibility(imeVisible ? View.GONE : View.VISIBLE);
            }
            scheduleBackdropCapture(16);
            return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    ? WindowInsets.CONSUMED
                    : insets.consumeSystemWindowInsets();
        });
    }

    private WebView ensureWebView(TabModel.Tab tab) {
        WebView existing = webViews.get(tab.id);
        if (existing != null) return existing;

        while (webViews.size() >= MAX_LIVE_WEBVIEWS) {
            int evictIdx = -1;
            for (int i = 0; i < webViews.size(); i++) {
                if (webViews.keyAt(i) != tab.id && webViews.keyAt(i) != tabModel.getActiveTabId()) {
                    evictIdx = i;
                    break;
                }
            }
            if (evictIdx < 0) break;
            WebView victim = webViews.valueAt(evictIdx);
            webContainer.removeView(victim);
            victim.destroy();
            webViews.removeAt(evictIdx);
        }

        WebView wv = new WebView(this);
        hardenWebView(wv, tab.id);
        webViews.put(tab.id, wv);
        webContainer.addView(wv, matchParent());
        return wv;
    }

    @SuppressWarnings("deprecation")
    private void hardenWebView(WebView wv, final int tabId) {
        WebSettings ws = wv.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setDatabaseEnabled(false);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        ws.setAllowFileAccessFromFileURLs(false);
        ws.setAllowUniversalAccessFromFileURLs(false);
        ws.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        ws.setGeolocationEnabled(false);
        ws.setSaveFormData(false);
        ws.setSavePassword(false);
        ws.setMediaPlaybackRequiresUserGesture(false);
        ws.setSupportZoom(true);
        ws.setBuiltInZoomControls(true);
        ws.setDisplayZoomControls(false);
        ws.setUseWideViewPort(true);
        ws.setLoadWithOverviewMode(true);
        ws.setSupportMultipleWindows(true);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            ws.setSafeBrowsingEnabled(true);
        }
        // Isolate cross-origin third-party cookies from the configured Portal session.
        CookieManager.getInstance().setAcceptThirdPartyCookies(wv, false);

        wv.setBackgroundColor(Color.TRANSPARENT);
        wv.setOnScrollChangeListener((view, sx, sy, osx, osy) -> scheduleBackdropCapture(24));

        wv.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onProgressChanged(WebView view, int newProgress) {
                TabModel.Tab t = tabModel.findById(tabId);
                if (t == null) return;
                t.progress = newProgress;
                t.isLoading = newProgress < 100;
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
                    scheduleBackdropCapture(60);
                }
            }

            @Override
            public void onReceivedTitle(WebView view, String title) {
                TabModel.Tab t = tabModel.findById(tabId);
                if (t == null || title == null || title.trim().isEmpty()) return;
                t.title = title.trim();
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
                }
            }

            @Override
            public boolean onCreateWindow(WebView view, boolean isDialog, boolean isUserGesture, android.os.Message resultMsg) {
                if (!isUserGesture) return false;
                WebView.HitTestResult hit = view.getHitTestResult();
                String targetUrl = hit != null ? hit.getExtra() : null;
                if (targetUrl != null) {
                    PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(targetUrl, prefs.getPortalOrigin());
                    if (ev.isAllowed()) {
                        TabModel.Tab created = tabModel.createTab(ev.normalizedUrl, getString(R.string.new_tab_title), true);
                        if (created != null) {
                            navigateTab(created.id, ev.normalizedUrl, false);
                            return true;
                        }
                    }
                }
                return false;
            }
        });

        wv.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                if (request == null || request.getUrl() == null) return true;
                String url = request.getUrl().toString();
                PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, prefs.getPortalOrigin());
                if (ev.isAllowed()) {
                    return false;
                }
                if (request.isForMainFrame()) {
                    recordPolicyBlock(tabId, ev);
                    if (tabId == tabModel.getActiveTabId()) {
                        refreshChrome();
                    }
                }
                return true;
            }

            @Override
            public void onPageStarted(WebView view, String url, android.graphics.Bitmap favicon) {
                TabModel.Tab t = tabModel.findById(tabId);
                if (t == null) return;
                t.isLoading = true;
                t.errorKind = TabModel.ErrorKind.NONE;
                PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, prefs.getPortalOrigin());
                if (ev.isAllowed()) {
                    tabModel.updateCommitted(tabId, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
                }
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
                    scheduleBackdropCapture(50);
                }
            }

            @Override
            public void onPageCommitVisible(WebView view, String url) {
                syncTabNavigationState(tabId, view, url);
                scheduleBackdropCapture(40);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                TabModel.Tab t = tabModel.findById(tabId);
                if (t != null) t.isLoading = false;
                syncTabNavigationState(tabId, view, url);
                scheduleBackdropCapture(50);
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request == null || !request.isForMainFrame()) return;
                String failed = request.getUrl() != null ? request.getUrl().toString() : "";
                String desc = error != null && error.getDescription() != null
                        ? error.getDescription().toString()
                        : "Network error.";
                tabModel.updateError(tabId, TabModel.ErrorKind.OFFLINE,
                        getString(R.string.error_offline_title), desc, failed);
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
                    scheduleBackdropCapture(0);
                }
            }

            @Override
            public void onReceivedSslError(WebView view, SslErrorHandler handler, SslError error) {
                if (handler != null) {
                    handler.cancel();
                }
                String failed = error != null ? error.getUrl() : "";
                String reason = describeSslError(error);
                tabModel.updateError(tabId, TabModel.ErrorKind.TLS,
                        getString(R.string.error_tls_title), reason, failed);
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
                    scheduleBackdropCapture(0);
                }
            }

            @Override
            public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
                webContainer.removeView(view);
                webViews.remove(tabId);
                view.destroy();
                TabModel.Tab t = tabModel.findById(tabId);
                tabModel.updateError(tabId, TabModel.ErrorKind.RENDERER_GONE,
                        getString(R.string.error_renderer_title),
                        "The web renderer stopped unexpectedly. Tap Retry to reload.",
                        t != null ? t.url : "");
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
                }
                return true;
            }
        });
    }

    private void syncTabNavigationState(int tabId, WebView view, String url) {
        TabModel.Tab t = tabModel.findById(tabId);
        if (t == null) return;
        t.canGoBack = view.canGoBack();
        t.canGoForward = view.canGoForward();
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, prefs.getPortalOrigin());
        if (ev.isAllowed()) {
            tabModel.updateCommitted(tabId, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
        }
        if (tabId == tabModel.getActiveTabId()) {
            refreshChrome();
        }
    }

    private void navigateTab(int tabId, String rawInput, boolean userTyped) {
        TabModel.Tab tab = tabModel.findById(tabId);
        if (tab == null) return;
        PortalUriPolicy.Origin portalOrigin = prefs.getPortalOrigin();
        PortalUriPolicy.Evaluation ev = userTyped
                ? PortalUriPolicy.evaluateUserInput(rawInput, portalOrigin)
                : PortalUriPolicy.evaluate(rawInput, portalOrigin);

        tabModel.selectTab(tabId);
        if (!ev.isAllowed()) {
            recordPolicyBlock(tabId, ev);
            showActiveTab();
            refreshChrome();
            scheduleBackdropCapture(0);
            return;
        }
        tabModel.clearError(tabId);
        tabModel.updateCommitted(tabId, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
        WebView wv = ensureWebView(tab);
        showActiveTab();
        wv.loadUrl(ev.normalizedUrl);
        refreshChrome();
    }

    private void recordPolicyBlock(int tabId, PortalUriPolicy.Evaluation ev) {
        TabModel.ErrorKind kind;
        String title;
        switch (ev.decision) {
            case BLOCK_CLEARTEXT:
                kind = TabModel.ErrorKind.CLEARTEXT;
                title = getString(R.string.error_cleartext_title);
                break;
            case BLOCK_UNSAFE_SCHEME:
                kind = TabModel.ErrorKind.BLOCKED_SCHEME;
                title = getString(R.string.error_unsafe_title);
                break;
            case BLOCK_EMBEDDED_CREDENTIALS:
                kind = TabModel.ErrorKind.CREDENTIALS;
                title = getString(R.string.error_credentials_title);
                break;
            default:
                kind = TabModel.ErrorKind.INVALID_URL;
                title = getString(R.string.error_invalid_title);
                break;
        }
        tabModel.updateError(tabId, kind, title, ev.reason, ev.normalizedUrl);
    }

    private void retryActiveTab() {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null) return;
        String target = !active.failedUrl.isEmpty() ? active.failedUrl : active.url;
        if (target.isEmpty()) target = prefs.getPortalHomeUrl();
        navigateTab(active.id, target, false);
    }

    private void showActiveTab() {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null) return;
        for (int i = 0; i < webViews.size(); i++) {
            int id = webViews.keyAt(i);
            WebView wv = webViews.valueAt(i);
            wv.setVisibility(id == active.id && active.errorKind == TabModel.ErrorKind.NONE
                    ? View.VISIBLE : View.GONE);
        }
    }

    private void refreshChrome() {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null) return;

        showActiveTab();
        if (!addressEditing) {
            String shown = !active.committedOrigin.isEmpty() ? active.committedOrigin : active.url;
            addressField.setText(shown);
        }

        if (active.errorKind != TabModel.ErrorKind.NONE) {
            securityIcon.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.ERROR, tokens.error));
            originBadge.setVisibility(View.GONE);
        } else if (active.lookalikeWarning) {
            securityIcon.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.WARNING, tokens.warn));
            styleOriginBadge(getString(R.string.badge_lookalike), tokens.warn);
        } else if (active.isPortal) {
            securityIcon.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.LOCK, tokens.ok));
            styleOriginBadge(getString(R.string.badge_portal), tokens.ok);
        } else if (!active.committedOrigin.isEmpty()) {
            securityIcon.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.GLOBE, tokens.info));
            styleOriginBadge(getString(R.string.badge_https), tokens.info);
        } else {
            securityIcon.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.GLOBE, tokens.textSecondary));
            originBadge.setVisibility(View.GONE);
        }

        reloadStopBtn.setImageDrawable(BrowserChromeIcons.of(
                active.isLoading ? BrowserChromeIcons.Kind.STOP : BrowserChromeIcons.Kind.RELOAD,
                tokens.textPrimary));
        reloadStopBtn.setContentDescription(getString(
                active.isLoading ? R.string.action_stop : R.string.action_reload));

        progressBar.setVisibility(active.isLoading ? View.VISIBLE : View.INVISIBLE);
        progressBar.setProgress(Math.max(0, Math.min(100, active.progress)));

        WebView wv = webViews.get(active.id);
        boolean canBack = wv != null && wv.canGoBack();
        boolean canFwd = wv != null && wv.canGoForward();
        backBtn.setEnabled(canBack);
        backBtn.setAlpha(canBack ? 1f : 0.40f);
        forwardBtn.setEnabled(canFwd);
        forwardBtn.setAlpha(canFwd ? 1f : 0.40f);
        tabsBtn.setImageDrawable(BrowserChromeIcons.tabCount(tabModel.count(), tokens.textPrimary));

        if (active.errorKind != TabModel.ErrorKind.NONE) {
            errorOverlay.setVisibility(View.VISIBLE);
            boolean isTls = active.errorKind == TabModel.ErrorKind.TLS;
            errorIcon.setImageDrawable(BrowserChromeIcons.of(
                    isTls ? BrowserChromeIcons.Kind.WARNING : BrowserChromeIcons.Kind.ERROR,
                    isTls ? tokens.warn : tokens.error));
            errorTitle.setText(active.errorTitle);
            errorDetail.setText(active.errorDetail);
            errorUrl.setText(active.failedUrl);
            errorUrl.setVisibility(active.failedUrl.isEmpty() ? View.GONE : View.VISIBLE);
        } else {
            errorOverlay.setVisibility(View.GONE);
        }
    }

    private void styleOriginBadge(String text, int accentColor) {
        originBadge.setVisibility(View.VISIBLE);
        originBadge.setText(text);
        originBadge.setTextColor(accentColor);
        GradientDrawable pill = new GradientDrawable();
        pill.setColor(MiOSGlassGeometry.withAlpha(accentColor, tokens.isDark ? 0.16f : 0.12f));
        pill.setStroke(Math.max(1, Math.round(tokens.hairlinePx)), MiOSGlassGeometry.withAlpha(accentColor, 0.38f));
        pill.setCornerRadius(tokens.dp(99f));
        originBadge.setBackground(pill);
    }

    private void enterAddressEdit() {
        addressEditing = true;
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) {
            addressField.setText(active.url);
            addressField.selectAll();
        }
        originBadge.setVisibility(View.GONE);
    }

    private void exitAddressEdit(boolean hideIme) {
        addressEditing = false;
        addressField.clearFocus();
        if (hideIme) hideKeyboard(addressField);
        refreshChrome();
    }

    private void submitAddress() {
        String raw = addressField.getText() == null ? "" : addressField.getText().toString();
        exitAddressEdit(true);
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) {
            navigateTab(active.id, raw, true);
        }
    }

    private void showTabSwitcher() {
        exitAddressEdit(true);
        captureBackdropNow();
        rebuildTabSwitcherList();
        tabSwitcherOverlay.setVisibility(View.VISIBLE);
        applyWindowBlur(true);
    }

    private void hideTabSwitcher() {
        tabSwitcherOverlay.setVisibility(View.GONE);
        applyWindowBlur(settingsOverlay.getVisibility() == View.VISIBLE);
    }

    private void rebuildTabSwitcherList() {
        tabSwitcherTitle.setText(getString(R.string.action_tabs) + " (" + tabModel.count() + ")");
        tabListContainer.removeAllViews();
        int activeId = tabModel.getActiveTabId();

        for (TabModel.Tab tab : tabModel.getTabs()) {
            boolean isActive = tab.id == activeId;
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(Gravity.CENTER_VERTICAL);
            row.setPadding(tokens.dp(14f), tokens.dp(12f), tokens.dp(8f), tokens.dp(12f));
            row.setBackground(new MiOSGlassLayerDrawable(
                    row, root, tokens,
                    isActive ? MiOSGlassDrawable.Variant.ACTIVE_TAB : MiOSGlassDrawable.Variant.STANDARD,
                    tokens.cornerRadiusSmPx, this));
            LinearLayout.LayoutParams rlp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            rlp.topMargin = tokens.dp(8f);
            row.setLayoutParams(rlp);

            LinearLayout meta = new LinearLayout(this);
            meta.setOrientation(LinearLayout.VERTICAL);

            TextView title = new TextView(this);
            title.setText(tab.displayLabel());
            title.setSingleLine(true);
            title.setEllipsize(TextUtils.TruncateAt.END);
            title.setTypeface(Typeface.DEFAULT_BOLD);
            title.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
            title.setTextColor(tokens.textPrimary);

            TextView sub = new TextView(this);
            String badge = tab.errorKind != TabModel.ErrorKind.NONE ? "Error · "
                    : tab.lookalikeWarning ? "Different origin · "
                    : tab.isPortal ? "Portal · " : "HTTPS · ";
            sub.setText(badge + (!tab.committedOrigin.isEmpty() ? tab.committedOrigin : tab.url));
            sub.setSingleLine(true);
            sub.setEllipsize(TextUtils.TruncateAt.MIDDLE);
            sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
            sub.setTextColor(tab.errorKind != TabModel.ErrorKind.NONE ? tokens.error
                    : tab.lookalikeWarning ? tokens.warn
                    : tab.isPortal ? tokens.ok : tokens.info);

            meta.addView(title);
            meta.addView(sub);

            ImageButton close = makeIconButton(getString(R.string.action_close_tab), v -> {
                WebView victim = webViews.get(tab.id);
                if (victim != null) {
                    webContainer.removeView(victim);
                    victim.destroy();
                    webViews.remove(tab.id);
                }
                TabModel.Tab next = tabModel.closeTab(tab.id, prefs.getPortalHomeUrl());
                if (next != null && webViews.get(next.id) == null && next.errorKind == TabModel.ErrorKind.NONE) {
                    navigateTab(next.id, next.url.isEmpty() ? prefs.getPortalHomeUrl() : next.url, false);
                }
                rebuildTabSwitcherList();
                refreshChrome();
            });
            close.setMinimumWidth(tokens.touchTargetPx);
            close.setMinimumHeight(tokens.touchTargetPx);
            close.setImageDrawable(BrowserChromeIcons.of(BrowserChromeIcons.Kind.CLOSE, tokens.textPrimary));
            close.setBackgroundColor(Color.TRANSPARENT);

            row.addView(meta, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
            row.addView(close);
            row.setOnClickListener(v -> {
                tabModel.selectTab(tab.id);
                hideTabSwitcher();
                if (webViews.get(tab.id) == null && tab.errorKind == TabModel.ErrorKind.NONE && !tab.url.isEmpty()) {
                    navigateTab(tab.id, tab.url, false);
                } else {
                    showActiveTab();
                    refreshChrome();
                }
                scheduleBackdropCapture(32);
            });
            tabListContainer.addView(row);
        }
    }

    private void showSettings() {
        exitAddressEdit(true);
        captureBackdropNow();
        settingsUrlInput.setText(prefs.getPortalHomeUrl());
        settingsError.setVisibility(View.GONE);
        reducedTransparencySwitch.setChecked(prefs.isReducedTransparency());
        updateThemeButtons();
        settingsOverlay.setVisibility(View.VISIBLE);
        applyWindowBlur(true);
    }

    private void hideSettings() {
        settingsOverlay.setVisibility(View.GONE);
        hideKeyboard(settingsUrlInput);
        applyWindowBlur(tabSwitcherOverlay.getVisibility() == View.VISIBLE);
    }

    private void saveSettings() {
        String candidate = settingsUrlInput.getText() == null ? "" : settingsUrlInput.getText().toString();
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluateUserInput(candidate, null);
        if (!ev.isAllowed()) {
            settingsError.setText(ev.reason);
            settingsError.setVisibility(View.VISIBLE);
            return;
        }
        prefs.setPortalHomeUrl(ev.normalizedUrl);
        hideSettings();
        PortalUriPolicy.Origin portalOrigin = prefs.getPortalOrigin();
        for (TabModel.Tab t : tabModel.getTabs()) {
            PortalUriPolicy.Evaluation rev = PortalUriPolicy.evaluate(t.url, portalOrigin);
            if (rev.isAllowed()) {
                tabModel.updateCommitted(t.id, rev.normalizedUrl, rev.origin.display(), rev.isPortal(), rev.lookalikeWarning);
            }
        }
        refreshChrome();
    }

    private void selectThemeMode(PortalPreferences.ThemeMode mode) {
        prefs.setThemeMode(mode);
        tokens = MiOSThemeTokens.resolve(this, mode, prefs.isReducedTransparency());
        applyThemeAndGlass();
        refreshChrome();
        scheduleBackdropCapture(0);
    }

    private void updateThemeButtons() {
        PortalPreferences.ThemeMode current = prefs.getThemeMode();
        stylePill(themeSystemBtn, current == PortalPreferences.ThemeMode.SYSTEM
                ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                current == PortalPreferences.ThemeMode.SYSTEM ? tokens.primaryFg : tokens.textPrimary);
        stylePill(themeLightBtn, current == PortalPreferences.ThemeMode.LIGHT
                ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                current == PortalPreferences.ThemeMode.LIGHT ? tokens.primaryFg : tokens.textPrimary);
        stylePill(themeDarkBtn, current == PortalPreferences.ThemeMode.DARK
                ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                current == PortalPreferences.ThemeMode.DARK ? tokens.primaryFg : tokens.textPrimary);
    }

    private void applyWindowBlur(boolean open) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && getWindow() != null) {
            getWindow().setBackgroundBlurRadius(open && !tokens.reducedTransparency
                    ? Math.max(16, tokens.dp(24f)) : 0);
        }
    }

    private String describeSslError(SslError error) {
        if (error == null) return "The server certificate could not be verified.";
        switch (error.getPrimaryError()) {
            case SslError.SSL_UNTRUSTED: return "The certificate authority is not trusted.";
            case SslError.SSL_EXPIRED: return "The server certificate has expired.";
            case SslError.SSL_IDMISMATCH: return "The certificate host name does not match this address.";
            case SslError.SSL_NOTYETVALID: return "The server certificate is not yet valid.";
            case SslError.SSL_DATE_INVALID: return "The certificate date is invalid.";
            default: return "The TLS certificate failed verification.";
        }
    }

    private ImageButton makeIconButton(String description, View.OnClickListener listener) {
        ImageButton btn = new ImageButton(this);
        btn.setContentDescription(description);
        btn.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        btn.setOnClickListener(listener);
        btn.setFocusable(true);
        return btn;
    }

    private TextView makePillButton(String label, View.OnClickListener listener) {
        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setSingleLine(true);
        tv.setClickable(true);
        tv.setFocusable(true);
        tv.setOnClickListener(listener);
        return tv;
    }

    private void showKeyboard(View target) {
        InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
        if (imm != null) imm.showSoftInput(target, InputMethodManager.SHOW_IMPLICIT);
    }

    private void hideKeyboard(View target) {
        InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
        if (imm != null) imm.hideSoftInputFromWindow(target.getWindowToken(), 0);
    }

    private static FrameLayout.LayoutParams matchParent() {
        return new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
    }

    TabModel getTabModelForTest() { return tabModel; }
    MiOSThemeTokens getTokensForTest() { return tokens; }
    boolean isTabSwitcherVisibleForTest() { return tabSwitcherOverlay.getVisibility() == View.VISIBLE; }
    boolean isSettingsVisibleForTest() { return settingsOverlay.getVisibility() == View.VISIBLE; }
    String getAddressTextForTest() { return addressField.getText() == null ? "" : addressField.getText().toString(); }
    void openTabSwitcherForTest() { showTabSwitcher(); }
    void openSettingsForTest() { showSettings(); }
    void navigateForTest(String input) {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) navigateTab(active.id, input, true);
    }
    void setThemeModeForTest(PortalPreferences.ThemeMode mode) { selectThemeMode(mode); }
    boolean isErrorVisibleForTest() { return errorOverlay.getVisibility() == View.VISIBLE; }
}
