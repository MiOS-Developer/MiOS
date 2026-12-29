package io.mios.portal;

import android.animation.ValueAnimator;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.Drawable;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.net.http.SslError;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.provider.Settings;
import android.text.InputType;
import android.text.TextUtils;
import android.util.SparseArray;
import android.util.SparseBooleanArray;
import android.util.TypedValue;
import android.view.Choreographer;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.SslErrorHandler;
import android.webkit.WebBackForwardList;
import android.webkit.WebChromeClient;
import android.webkit.WebHistoryItem;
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

import java.util.List;

/**
 * Multi-tab native Android WebView browser for the MiOS Portal matching the MiOS Desktop Portal
 * browser architecture with 100% edge-to-edge canvas and bottom-bar-only floating crystal controls:
 *
 * - Full-bleed 100% edge-to-edge top-to-bottom living wallpaper + WebView behind system bars & cutout.
 * - ONE single 56dp ({@code mios_dock_height}) floating glass bottom dock ({@code edge_margin_px = 8dp},
 *   {@code inset_px = 6dp}, concentric {@code cornerRadius = 28dp}) hosting Back, Forward, clickable
 *   Address/Origin pill, Tabs and Tools in a contextual row; camera controls replace it in preview.
 * - Floating MiOS glass panes ({@code panel_transition_ms = 220ms}, {@code panel_pinned_gap_px = 2dp},
 *   {@code gap_px = 16dp}) for Address/Omnibox, Tabs, Tools (Portal Home, AI Chat, Bookmarks, History),
 *   and Settings, powered by the desktop-matched two-pass AGSL {@link MiOSHyprGlassShader}.
 * - Zero JS bridge, zero embedded credentials, strict HTTPS exact-origin validation.
 */
public class MainActivity extends Activity implements MiOSGlassLayerDrawable.BackdropProvider {
    static final String ACTION_OPEN_PORTAL_HOME = "io.mios.portal.action.OPEN_PORTAL_HOME";

    private static final String STATE_TABS = "mios_tab_model";
    private static final String STATE_ACTIVE_WEB = "mios_active_webview";
    private static final int MAX_LIVE_WEBVIEWS = 8;
    private static final float BACKDROP_SCALE = 0.25f;
    private static final long MIN_BACKDROP_INTERVAL_MS = 120L;

    private PortalPreferences prefs;
    private MiOSThemeTokens tokens;
    private TabModel tabModel;
    private final SparseArray<WebView> webViews = new SparseArray<>();
    private final SparseBooleanArray tabCommitted = new SparseBooleanArray();
    private final Handler uiHandler = new Handler(Looper.getMainLooper());
    private Bundle pendingRestoreWebState;
    private String pendingInitialUrl;
    private boolean webInitInProgress = false;
    private boolean destroyed = false;
    private boolean firstFrameDrawn = false;

    private FrameLayout root;
    private FrameLayout backdropLayer;
    private MiOSBackdropView backdropView;
    private final PortalNativeBackdrop.Diagnostics backdropDiagnostics =
            new PortalNativeBackdrop.Diagnostics(PortalNativeBackdrop.Host.BROWSER);
    private WebView nativeWallpaperView;
    private String nativeWallpaperUrl;
    private PortalUriPolicy.Origin nativeWallpaperOrigin;
    private long nativeWallpaperGeneration;
    private boolean nativeWallpaperReady;
    private boolean nativeWallpaperInteracting;
    private final Runnable nativeWallpaperIdle = () -> {
        nativeWallpaperInteracting = false;
        updateNativeWallpaperAnimation();
    };
    private FrameLayout webContainer;
    private FrameLayout loadingPlaceholderHost;
    private LinearLayout loadingPlaceholderCard;
    private ImageView loadingPlaceholderIcon;
    private TextView loadingPlaceholderTitle;
    private TextView loadingPlaceholderDetail;
    private ProgressBar loadingPlaceholderSpinner;
    private TextView loadingPlaceholderRetry;
    private static final long PORTAL_FIRST_PAINT_WARNING_MS = 20_000L;
    private WebView firstPaintView;
    private int firstPaintTabId;
    private String firstPaintGetUrl;
    private WebView disconnectedHome;
    private final Runnable reconnectHome = this::retryDisconnectedHome;
    private android.net.ConnectivityManager.NetworkCallback homeNetworkCallback;

    private void observeHomeNetwork() {
        if (homeNetworkCallback != null) return;
        android.net.ConnectivityManager manager = getSystemService(android.net.ConnectivityManager.class);
        if (manager == null) return;
        android.net.ConnectivityManager.NetworkCallback callback = new android.net.ConnectivityManager.NetworkCallback() {
            @Override public void onAvailable(android.net.Network network) {
                uiHandler.post(() -> {
                    if (!resumed || homeNetworkCallback != this || disconnectedHome == null) return;
                    uiHandler.removeCallbacks(reconnectHome);
                    uiHandler.postDelayed(reconnectHome, 750L);
                });
            }
        };
        try {
            manager.registerDefaultNetworkCallback(callback);
            homeNetworkCallback = callback;
        } catch (RuntimeException unavailable) {
            // Explicit Retry stays available if the network callback cannot be registered.
        }
    }

    private void stopObservingHomeNetwork() {
        uiHandler.removeCallbacks(reconnectHome);
        android.net.ConnectivityManager.NetworkCallback callback = homeNetworkCallback;
        homeNetworkCallback = null;
        if (callback == null) return;
        android.net.ConnectivityManager manager = getSystemService(android.net.ConnectivityManager.class);
        if (manager != null) {
            try { manager.unregisterNetworkCallback(callback); } catch (RuntimeException ignored) {}
        }
    }

    private void retryDisconnectedHome() {
        TabModel.Tab tab = tabModel.getActiveTab();
        if (!resumed || destroyed || disconnectedHome == null || tab == null
                || tab.errorKind != TabModel.ErrorKind.OFFLINE || tab.isLoading
                || disconnectedHome != webViews.get(tab.id) || !tab.url.equals(prefs.getPortalHomeUrl())) return;
        disconnectedHome = null;
        navigateTab(tab.id, prefs.getPortalHomeUrl(), false);
    }
    private boolean firstPaintSlow;

    // Bottom-bar-only chrome overlay (middleHost + single 56dp floating bottomDockWrap)
    private LinearLayout chromeOverlay;
    private FrameLayout bottomDockWrap;
    private boolean desktopOwnsDock;
    private String desktopGrid;
    private DesktopPip desktopPip;

    private boolean pinningDesktop() {
        return desktopPip != null && desktopPip.busy();
    }
    private FrameLayout bottomDock;
    private LinearLayout dockRow;
    private LinearLayout mediaDockRow;
    private LinearLayout omniboxPill;
    private ImageView securityIcon;
    private TextView omniboxLabel;
    private ImageButton reloadStopBtn;
    private ProgressBar progressBar;
    private ImageButton backBtn;
    private ImageButton forwardBtn;
    private ImageButton tabsBtn;
    private ImageButton toolsBtn;

    private LinearLayout errorOverlay;
    private LinearLayout errorCard;
    private ImageView errorIcon;
    private TextView errorTitle;
    private TextView errorDetail;
    private TextView errorUrl;
    private TextView retryBtn;
    private TextView editAddrBtn;
    private TextView errorHomeBtn;
    private TextView errorMeshPresetBtn;

    // Floating Glass Omnibox / Address Pane
    private FrameLayout omniboxOverlay;
    private LinearLayout omniboxCard;
    private TextView omniboxPaneTitle;
    private TextView originBadge;
    private EditText addressField;
    private TextView omniboxHomeBtn;
    private TextView omniboxCancelBtn;
    private TextView omniboxGoBtn;

    // Floating Glass Tabs Pane
    private FrameLayout tabSwitcherOverlay;
    private LinearLayout tabSwitcherCard;
    private LinearLayout tabListContainer;
    private TextView tabSwitcherTitle;
    private TextView tabNewBtn;
    private TextView tabDoneBtn;

    // Floating Glass Tools Pane (Portal Home, AI Chat, Bookmarks, History)
    private FrameLayout toolsOverlay;
    private LinearLayout toolsCard;
    private PortalMediaPreview mediaPreview;
    private TextView toolsTitle;
    private TextView toolsDoneBtn, toolsForwardBtn, toolsReloadBtn, toolsSettingsBtn;
    private TextView toolsLauncherBtn;
    private TextView toolsTerminalBtn;
    private TextView toolsVpnBtn;
    private TextView toolsHomeBtn;
    private TextView toolsAiChatBtn;
    private TextView toolsBookmarkToggleBtn;
    private TextView toolsBookmarksHeading;
    private LinearLayout toolsBookmarksContainer;
    private TextView toolsHistoryHeading;
    private LinearLayout toolsHistoryContainer;

    // Floating Glass Settings Pane
    private FrameLayout settingsOverlay;
    private LinearLayout settingsCard;
    private EditText settingsUrlInput;
    private TextView settingsMeshPresetBtn;
    private TextView settingsError;
    private TextView themeSystemBtn;
    private TextView themeLightBtn;
    private TextView themeDarkBtn;
    private Switch reducedTransparencySwitch;

    private final Bitmap[] backdropBuffers = new Bitmap[2];
    private final Canvas[] backdropCanvases = new Canvas[2];
    private volatile int activeBackdropIndex = 0;
    private boolean captureScheduled = false;
    private long lastBackdropAttemptMs;
    private float backdropPhase = 0f;
    private boolean resumed = false;

    private boolean imeVisible = false;
    private boolean aiModeActive = false;
    private BrowserChromeIcons.AgentGlowRingDrawable toolsGlowDrawable;
    private int insetTop = 0;
    private int insetBottom = 0;
    private int insetLeft = 0;
    private int insetRight = 0;
    private OnBackInvokedCallback backCallback;

    private final Bitmap[] dockCropBuffers = new Bitmap[2];
    private final Canvas[] dockCropCanvases = new Canvas[2];
    private final int[] browserDockLoc = new int[2];
    private final int[] browserBackdropLoc = new int[2];
    private int dockCropIndex;
    private int[] dockCropRect;
    private WebView dockCropView;
    private WebView pendingScrollView;
    private long lastDockCropMs;
    private double lastDockCropCostMs;
    private boolean dockScrollCaptureScheduled;

    private final Runnable dockScrollCapture = () -> {
        dockScrollCaptureScheduled = false;
        captureDockCrop(pendingScrollView);
    };

    private final Runnable dockScrollSettled = () -> {
        // Replace any throttled slot with one fresh final frame after a fling stops.
        uiHandler.removeCallbacks(dockScrollCapture);
        dockScrollCaptureScheduled = false;
        captureDockCrop(pendingScrollView);
        pendingScrollView = null;
    };

    private final Runnable captureRunnable = () -> {
        captureScheduled = false;
        captureBackdropNow();
    };

    private final Runnable deferredWebInitRunnable = this::ensureActiveTabWebViewReady;

    private final Choreographer.FrameCallback firstFrameCallback = frameTimeNanos -> {
        if (destroyed || isFinishing()) return;
        firstFrameDrawn = true;
        uiHandler.post(deferredWebInitRunnable);
        if (resumed) scheduleBackdropCapture(50);
    };

    private final Runnable livingPulseRunnable = new Runnable() {
        @Override
        public void run() {
            if (!resumed || tokens == null || tokens.reducedTransparency) return;
            boolean glowVisible = aiModeActive
                    || (toolsOverlay != null && toolsOverlay.getVisibility() == View.VISIBLE);
            if (!glowVisible || toolsGlowDrawable == null) return;
            backdropPhase += 0.08f;
            toolsGlowDrawable.setAngleDeg((backdropPhase * 45f) % 360f);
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
            pendingRestoreWebState = saved.getBundle(STATE_ACTIVE_WEB);
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null && pendingRestoreWebState == null
                    && !active.url.isEmpty() && active.errorKind == TabModel.ErrorKind.NONE) {
                pendingInitialUrl = active.url;
            }
        } else if (!deferColdIncomingIntent(getIntent())) {
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null) {
                String homeUrl = prefs.getPortalHomeUrl();
                pendingInitialUrl = homeUrl;
                PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(homeUrl, prefs.getPortalOrigin());
                if (ev.isAllowed()) {
                    tabModel.updateCommitted(active.id, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
                }
            }
        }
        refreshChrome();
        // Defer Vanadium/WebView instantiation and glass capture until after the first frame draws so cold start
        // stays well under Android's 10s start timeout even under heavy host CPU contention.
        Choreographer.getInstance().postFrameCallback(firstFrameCallback);
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (mediaPreview != null) mediaPreview.setForeground(true);
        resumed = true;
        if (desktopPip != null) desktopPip.resumed(true);
        observeHomeNetwork();
        // A restored view can resume without a fresh commit or inset callback.
        if (!pinningDesktop()) {
            updateDesktopDock();
            root.requestApplyInsets();
            applyWebSafeAreaInsetsToAll();
        }
        updateNativeWallpaper();
        updateLivingPulseSchedule();
        scheduleBackdropCapture(50);
    }

    private void updateLivingPulseSchedule() {
        uiHandler.removeCallbacks(livingPulseRunnable);
        boolean glowVisible = aiModeActive
                || (toolsOverlay != null && toolsOverlay.getVisibility() == View.VISIBLE);
        if (resumed && tokens != null && !tokens.reducedTransparency && glowVisible && toolsGlowDrawable != null) {
            uiHandler.postDelayed(livingPulseRunnable, 120);
        }
    }

    @Override
    protected void onPause() {
        resumed = false;
        if (desktopPip != null) desktopPip.resumed(false);
        stopObservingHomeNetwork();
        uiHandler.removeCallbacks(nativeWallpaperIdle);
        nativeWallpaperInteracting = false;
        updateNativeWallpaperAnimation();
        if (mediaPreview != null) mediaPreview.setForeground(false);
        uiHandler.removeCallbacks(livingPulseRunnable);
        uiHandler.removeCallbacks(captureRunnable);
        uiHandler.removeCallbacks(dockScrollCapture);
        uiHandler.removeCallbacks(dockScrollSettled);
        dockScrollCaptureScheduled = false;
        pendingScrollView = null;
        dockCropView = null;
        captureScheduled = false;
        super.onPause();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (pinningDesktop()) return; // do not replace a pinned, authenticated client
        setIntent(intent);
        if (intent != null && ACTION_OPEN_PORTAL_HOME.equals(intent.getAction())) {
            openLauncherPortalHome();
            return;
        }
        // A warm launcher tap resumes the current task. Only an explicit Home
        // action may replace a desktop, a sign-in form or a deep-linked route.
        if (intent != null && Intent.ACTION_MAIN.equals(intent.getAction())
                && (intent.hasCategory(Intent.CATEGORY_LAUNCHER)
                    || intent.hasCategory(Intent.CATEGORY_LEANBACK_LAUNCHER))) {
            ensureActiveTabWebViewReady();
            showActiveTab();
            return;
        }
        handleIncomingIntent(intent, false);
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        if (pinningDesktop()) return;
        closeMediaPreview();
        dockCropView = null;
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        applyThemeAndGlass();
        refreshChrome();
        if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            rebuildTabSwitcherList();
        }
        if (toolsOverlay.getVisibility() == View.VISIBLE) {
            rebuildToolsPane();
        }
        scheduleBackdropCapture(60);
    }

    @Override
    public void onPictureInPictureModeChanged(boolean inPip, Configuration configuration) {
        super.onPictureInPictureModeChanged(inPip, configuration);
        if (desktopPip == null) return;
        desktopPip.mode(inPip);
        if (!inPip && !isFinishing()) {
            tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
            applyThemeAndGlass();
            refreshChrome();
            root.requestApplyInsets();
        }
    }

    @Override
    protected void onStop() {
        if (pinningDesktop()) desktopPip.conceal();
        super.onStop();
    }

    @Override
    public boolean dispatchTouchEvent(android.view.MotionEvent event) {
        return pinningDesktop() || super.dispatchTouchEvent(event);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (pinningDesktop() && !event.isSystem()) return true;
        return super.dispatchKeyEvent(event);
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
                } else if (pendingRestoreWebState != null) {
                    out.putBundle(STATE_ACTIVE_WEB, pendingRestoreWebState);
                }
            }
        }
    }

    @Override
    protected void onDestroy() {
        destroyed = true;
        if (desktopPip != null) desktopPip.destroy();
        if (mediaPreview != null) mediaPreview.destroy();
        Choreographer.getInstance().removeFrameCallback(firstFrameCallback);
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
        for (int i = 0; i < backdropBuffers.length; i++) {
            if (backdropBuffers[i] != null) {
                backdropBuffers[i].recycle();
                backdropBuffers[i] = null;
                backdropCanvases[i] = null;
            }
        }
        stopObservingHomeNetwork();
        disconnectedHome = null;
        super.onDestroy();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (mediaPreview != null) mediaPreview.setForeground(resumed && hasFocus);
        updateNativeWallpaperAnimation();
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (mediaPreview != null) mediaPreview.permissionResult(requestCode, grantResults);
    }

    private void closeMediaPreview() {
        if (mediaPreview != null && mediaPreview.isOpen()) mediaPreview.close();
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
        return backdropBuffers[activeBackdropIndex];
    }

    @Override
    public float getBackdropScaleX() {
        Bitmap bmp = backdropBuffers[activeBackdropIndex];
        if (bmp == null || backdropLayer.getWidth() <= 0) return BACKDROP_SCALE;
        return (float) bmp.getWidth() / (float) backdropLayer.getWidth();
    }

    @Override
    public float getBackdropScaleY() {
        Bitmap bmp = backdropBuffers[activeBackdropIndex];
        if (bmp == null || backdropLayer.getHeight() <= 0) return BACKDROP_SCALE;
        return (float) bmp.getHeight() / (float) backdropLayer.getHeight();
    }

    private void invalidateMediaDock() {
        if (bottomDock == null || mediaDockRow == null) return;
        boolean mediaOpen = mediaPreview.isOpen();
        int browserVisibility = mediaOpen ? View.GONE : View.VISIBLE;
        if (dockRow.getVisibility() != browserVisibility) {
            dockRow.setVisibility(browserVisibility);
            mediaDockRow.setVisibility(mediaOpen ? View.VISIBLE : View.GONE);
            webContainer.setImportantForAccessibility(mediaOpen
                    ? View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
                    : View.IMPORTANT_FOR_ACCESSIBILITY_AUTO);
            updateDockProgress();
            updateDesktopDock();
            updateNativeWallpaperAnimation();
        }
        if (mediaPreview.getBackdropBitmap() == null
                && bottomDock.getBackground() instanceof MiOSGlassLayerDrawable) {
            ((MiOSGlassLayerDrawable) bottomDock.getBackground()).clearBackdropCache();
        }
        bottomDock.invalidate();
        if (!mediaPreview.isOpen()) scheduleBackdropCapture(50);
    }

    private void applyOpaqueWebBackdrop(WebView view, String url) {
        view.setBackgroundColor(PortalNativeBackdrop.opaqueBackdropColor(
                url, prefs.getPortalOrigin(), tokens.pageBg));
    }

    private void clearNativeWallpaper(WebView view, boolean removeMarker) {
        if (nativeWallpaperView != view || view == null) return;
        ++nativeWallpaperGeneration;
        // Pending and ordinary pages stay opaque. Preserve a theme-colored surface only on Portal.
        applyOpaqueWebBackdrop(view, view.getUrl());
        if (removeMarker && !destroyed) {
            String script = PortalNativeBackdrop.markerScript(nativeWallpaperOrigin, false);
            try {
                if (!script.isEmpty()) view.evaluateJavascript(script, null);
            } catch (RuntimeException ignored) {
                // Detached/failed renderer: the native surface is already opaque.
            }
        }
        nativeWallpaperView = null;
        nativeWallpaperUrl = null;
        nativeWallpaperOrigin = null;
        nativeWallpaperReady = false;
        uiHandler.removeCallbacks(nativeWallpaperIdle);
        nativeWallpaperInteracting = false;
        updateNativeWallpaperAnimation();
        backdropView.setLiveEnabled(false);
    }

    private void updateNativeWallpaper() {
        if (!resumed || destroyed || backdropView == null || tokens == null) return;
        TabModel.Tab active = tabModel.getActiveTab();
        WebView view = active == null ? null : webViews.get(active.id);
        PortalUriPolicy.Origin origin = prefs.getPortalOrigin();
        String url = view == null ? null : view.getUrl();
        boolean eligible = active != null && tabCommitted.get(active.id)
                && !active.isLoading && active.errorKind == TabModel.ErrorKind.NONE
                && PortalNativeBackdrop.allowed(url, origin, tokens.reducedTransparency);
        if (nativeWallpaperView != null && (!eligible || nativeWallpaperView != view
                || !java.util.Objects.equals(url, nativeWallpaperUrl)
                || !java.util.Objects.equals(origin, nativeWallpaperOrigin))) {
            clearNativeWallpaper(nativeWallpaperView, true);
        }
        if (!eligible || nativeWallpaperView != null) {
            if (!eligible && active != null && view != null && tabCommitted.get(active.id)
                    && !active.isLoading && active.errorKind == TabModel.ErrorKind.NONE) {
                backdropDiagnostics.note(tokens.reducedTransparency
                        ? PortalNativeBackdrop.Reason.NATIVE_REDUCED_TRANSPARENCY
                        : PortalNativeBackdrop.Reason.NOT_HOME);
            }
            return;
        }
        nativeWallpaperView = view;
        nativeWallpaperUrl = url;
        nativeWallpaperOrigin = origin;
        long generation = ++nativeWallpaperGeneration;
        try {
            view.evaluateJavascript(PortalNativeBackdrop.markerScript(origin, true), result -> {
                if (destroyed || generation != nativeWallpaperGeneration) return;
                if (!resumed) {
                    clearNativeWallpaper(view, true);
                    return;
                }
                TabModel.Tab current = tabModel.getActiveTab();
                if (current == null || webViews.get(current.id) != view
                        || current.errorKind != TabModel.ErrorKind.NONE
                        || !java.util.Objects.equals(url, view.getUrl())
                        || !java.util.Objects.equals(origin, prefs.getPortalOrigin())
                        || tokens.reducedTransparency) return;
                PortalNativeBackdrop.Reason reason = PortalNativeBackdrop.decodeReason(result);
                backdropDiagnostics.note(reason);
                if (reason != PortalNativeBackdrop.Reason.READY) return;
                nativeWallpaperReady = true;
                backdropView.setLiveEnabled(true);
                view.setBackgroundColor(Color.TRANSPARENT);
                backdropDiagnostics.applied(loadingPlaceholderHost != null && loadingPlaceholderHost.isShown(),
                        backdropView.isLive());
                updateNativeWallpaperAnimation();
            });
        } catch (RuntimeException detachedRenderer) {
            backdropDiagnostics.note(PortalNativeBackdrop.Reason.PROBE_UNAVAILABLE);
            clearNativeWallpaper(view, false);
        }
    }

    private void updateNativeWallpaperAnimation() {
        if (backdropView == null) return;
        boolean motion = Build.VERSION.SDK_INT < Build.VERSION_CODES.O || ValueAnimator.areAnimatorsEnabled();
        backdropView.setAnimating(nativeWallpaperReady && resumed && hasWindowFocus()
                && !nativeWallpaperInteracting && motion && (mediaPreview == null || !mediaPreview.isOpen()));
    }

    private void deferNativeWallpaperWhileInteracting(WebView view) {
        if (nativeWallpaperView != view) return;
        if (!nativeWallpaperInteracting) {
            nativeWallpaperInteracting = true;
            updateNativeWallpaperAnimation();
        }
        uiHandler.removeCallbacks(nativeWallpaperIdle);
        uiHandler.postDelayed(nativeWallpaperIdle, 240);
    }

    private WebView hostedGlassView;
    private WebView hostedGlassProbeView;
    private String hostedGlassUrl;
    private MiOSHostedGlassMaterial hostedDockGlass;
    private long hostedGlassGeneration;

    private MiOSHostedGlassMaterial activeHostedDockGlass() {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null || hostedGlassView == null || hostedDockGlass == null
                || active.errorKind != TabModel.ErrorKind.NONE
                || webViews.get(active.id) != hostedGlassView
                || !java.util.Objects.equals(hostedGlassUrl, hostedGlassView.getUrl())) return null;
        return hostedDockGlass;
    }

    private void clearHostedDockGlass(WebView view) {
        if (hostedGlassProbeView == view) {
            ++hostedGlassGeneration;
            hostedGlassProbeView = null;
        }
        if (hostedGlassView == view) {
            hostedGlassView = null;
            hostedGlassUrl = null;
            hostedDockGlass = null;
            applyHostedDockInk();
        }
    }

    private void applyHostedDockInk() {
        if (bottomDock == null) return;
        MiOSHostedGlassMaterial hosted = activeHostedDockGlass();
        int ink = hosted == null ? tokens.textPrimary : hosted.ink;
        omniboxLabel.setTextColor(ink);
        android.content.res.ColorStateList glyphTint = android.content.res.ColorStateList.valueOf(ink);
        for (ImageButton icon : new ImageButton[]{backBtn, forwardBtn, tabsBtn, toolsBtn, reloadStopBtn})
            icon.setImageTintList(glyphTint);
        bottomDock.invalidate();
    }

    private void readHostedDockGlass(WebView view) {
        readHostedDockGlass(view, false);
    }

    private void readHostedDockGlass(WebView view, boolean fresh) {
        TabModel.Tab active = tabModel.getActiveTab();
        PortalUriPolicy.Origin origin = prefs.getPortalOrigin();
        String url = view == null ? null : view.getUrl();
        if (active == null || view == null || webViews.get(active.id) != view
                || !PortalSwipeContract.isHomeUrl(url, origin)) return;

        if (!fresh && hostedGlassProbeView == view) return;
        long generation = ++hostedGlassGeneration;
        hostedGlassProbeView = view;
        try {
            view.evaluateJavascript(hostedGlassQuery(origin), result -> {
                if (generation != hostedGlassGeneration) return;
                hostedGlassProbeView = null;
                TabModel.Tab current = tabModel.getActiveTab();
                if (current == null || webViews.get(current.id) != view
                        || !java.util.Objects.equals(url, view.getUrl())
                        || !java.util.Objects.equals(origin, prefs.getPortalOrigin())) return;
                hostedGlassView = view;
                hostedGlassUrl = url;
                hostedDockGlass = MiOSHostedGlassMaterial.decode(result);
                applyHostedDockInk();
            });
        } catch (RuntimeException tornDown) {
            clearHostedDockGlass(view);
        }
    }

    static String hostedGlassQuery(PortalUriPolicy.Origin origin) {
        if (origin == null || !"https".equals(origin.scheme)) return "null";
        // Convert only the fixed presentation roles to sRGB. No site pixels, text, input data or JS bridge.
        return "(()=>{if(window.top!==window||location.origin!==" + quoteJsString(origin.display())
                + "||location.pathname!=='/')return null;"
                + "const top=document.querySelector('.mh-shell[data-portal-dock]>.mh-top');if(!top)return null;"
                + "const rt=document.documentElement,rs=getComputedStyle(rt),s=document.createElement('span'),"
                + "c=document.createElement('canvas');s.style.display='none';rt.appendChild(s);c.width=c.height=1;"
                + "try{const p=c.getContext('2d',{willReadFrequently:true});if(!p)return null;"
                + "const roles=['--mh-fill-tint','--mh-g-tint','--mh-line','--mh-solid','--c-text'];"
                + "const colors=roles.map((k,i)=>{if(!rs.getPropertyValue(k).trim()){if(i===1)return 0;throw 0;}"
                + "s.style.color='var('+k+')';p.clearRect(0,0,1,1);p.fillStyle=getComputedStyle(s).color;"
                + "p.fillRect(0,0,1,1);const d=p.getImageData(0,0,1,1).data;"
                + "return ((d[3]<<24)|(d[0]<<16)|(d[1]<<8)|d[2])>>>0;});"
                + "colors.push(matchMedia('(prefers-reduced-transparency: reduce)').matches"
                + "||matchMedia('(forced-colors: active)').matches?1:0);"
                + "const sc=getComputedStyle(top),filter=sc.backdropFilter||sc.webkitBackdropFilter||'';"
                + "for(const f of ['saturate','brightness','contrast']){"
                + "const m=filter.match(new RegExp(f+'\\\\(([0-9.]+)(%)?\\\\)'));"
                + "const n=m?Number(m[1])/(m[2]?100:1):1;"
                + "colors.push(Math.round(Math.max(0,Math.min(4,Number.isFinite(n)?n:1))*1000));}"
                + "return colors;}catch(e){return null;}finally{s.remove();}})()";
    }

    private boolean canCaptureDockCrop(WebView view) {
        TabModel.Tab active = tabModel.getActiveTab();
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && resumed
                && tokens != null && !tokens.reducedTransparency && view != null && active != null && webViews.get(active.id) == view
                && active.errorKind == TabModel.ErrorKind.NONE
                && bottomDock != null && bottomDock.isShown() && bottomDock.isHardwareAccelerated() && !anyPaneVisible()
                && (mediaPreview == null || !mediaPreview.isOpen());
    }

    private boolean hasFreshDockCrop() {
        return dockCropRect != null && canCaptureDockCrop(dockCropView);
    }

    private void scheduleScrollDockCapture(WebView view) {
        if (!canCaptureDockCrop(view)) return;
        pendingScrollView = view;
        if (!dockScrollCaptureScheduled) {
            dockScrollCaptureScheduled = true;
            uiHandler.postDelayed(dockScrollCapture, PortalDockSampling.delayMs(
                    SystemClock.uptimeMillis(), lastDockCropMs, lastDockCropCostMs));
        }
        uiHandler.removeCallbacks(dockScrollSettled);
        uiHandler.postDelayed(dockScrollSettled, PortalDockSampling.SETTLE_MS);
    }

    private void captureDockCrop(WebView view) {
        if (!canCaptureDockCrop(view) || backdropLayer == null || webContainer == null) return;
        MiOSHostedGlassMaterial hosted = activeHostedDockGlass();
        if (hosted != null && hosted.opaque) return;
        long startNs = SystemClock.elapsedRealtimeNanos();
        lastDockCropMs = SystemClock.uptimeMillis();
        bottomDock.getLocationInWindow(browserDockLoc);
        backdropLayer.getLocationInWindow(browserBackdropLoc);
        int halo = Math.round(Math.max(tokens.dp(24), tokens.edgePassWidthPx * 3));
        int[] region = PortalDockSampling.crop(backdropLayer.getWidth(), backdropLayer.getHeight(),
                browserDockLoc[0] - browserBackdropLoc[0], browserDockLoc[1] - browserBackdropLoc[1],
                bottomDock.getWidth(), bottomDock.getHeight(), halo);
        if (region == null) return;

        int w = Math.max(8, Math.round(region[2] * BACKDROP_SCALE));
        int h = Math.max(8, Math.round(region[3] * BACKDROP_SCALE));
        int next = dockCropIndex ^ 1;
        Bitmap buffer = dockCropBuffers[next];
        Canvas canvas = dockCropCanvases[next];
        if (buffer == null || buffer.getWidth() != w || buffer.getHeight() != h) {
            // A preceding frame may still be retained by the hardware canvas through its BitmapShader.
            buffer = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
            dockCropBuffers[next] = buffer;
            canvas = new Canvas(buffer);
            dockCropCanvases[next] = canvas;
        }
        android.os.Trace.beginSection("MiOS_DockBackdropCrop");
        try {
            buffer.eraseColor(Color.TRANSPARENT);
            int checkpoint = canvas.save();
            try {
                canvas.scale((float) w / region[2], (float) h / region[3]);
                canvas.translate(-region[0], -region[1]);
                canvas.clipRect(region[0], region[1], region[0] + region[2], region[1] + region[3]);
                backdropView.draw(canvas);
                webContainer.draw(canvas);
            } finally {
                canvas.restoreToCount(checkpoint);
            }
            buffer.prepareToDraw();
            dockCropIndex = next;
            dockCropRect = region;
            dockCropView = view;
            bottomDock.invalidate();
        } catch (RuntimeException rejectedCanvas) {
            // Keep the last usable frame; the normal full-capture/fallback path remains intact.
        } finally {
            android.os.Trace.endSection();
            lastDockCropCostMs = (SystemClock.elapsedRealtimeNanos() - startNs) / 1_000_000.0;
        }
    }

    private Bitmap browserDockBackdropBitmap() {
        return hasFreshDockCrop() ? dockCropBuffers[dockCropIndex] : getBackdropBitmap();
    }

    private final MiOSGlassLayerDrawable.BackdropProvider dockBackdrop =
            new MiOSGlassLayerDrawable.BackdropProvider() {
                private boolean mediaOpen() { return mediaPreview != null && mediaPreview.isOpen(); }
                @Override public Bitmap getBackdropBitmap() {
                    return mediaOpen() ? mediaPreview.getBackdropBitmap() : browserDockBackdropBitmap();
                }
                @Override public float getBackdropScaleX() {
                    if (mediaOpen()) return mediaPreview.getBackdropScaleX();
                    if (hasFreshDockCrop()) return (float) dockCropBuffers[dockCropIndex].getWidth() / dockCropRect[2];
                    return MainActivity.this.getBackdropScaleX();
                }
                @Override public float getBackdropScaleY() {
                    if (mediaOpen()) return mediaPreview.getBackdropScaleY();
                    if (hasFreshDockCrop()) return (float) dockCropBuffers[dockCropIndex].getHeight() / dockCropRect[3];
                    return MainActivity.this.getBackdropScaleY();
                }
                @Override public int getBackdropInsetX() {
                    if (mediaOpen()) return mediaPreview.glassStageLeft();
                    return hasFreshDockCrop() ? dockCropRect[0] : 0;
                }
                @Override public int getBackdropInsetY() {
                    if (mediaOpen()) return mediaPreview.glassStageTop();
                    return hasFreshDockCrop() ? dockCropRect[1] : 0;
                }
                @Override public MiOSHostedGlassMaterial getHostedGlassMaterial() {
                    return mediaOpen() ? null : activeHostedDockGlass();
                }
            };

    private void scheduleBackdropCapture(long delayMs) {
        if (!firstFrameDrawn || !resumed || tokens == null || tokens.reducedTransparency || captureScheduled) return;
        captureScheduled = true;
        long spacing = MIN_BACKDROP_INTERVAL_MS - (SystemClock.uptimeMillis() - lastBackdropAttemptMs);
        uiHandler.postDelayed(captureRunnable, Math.max(delayMs, spacing));
    }

    private void captureBackdropNow() {
        if (!resumed || tokens == null || tokens.reducedTransparency || backdropLayer == null
                || (mediaPreview != null && mediaPreview.isOpen())) return;
        int lw = backdropLayer.getWidth();
        int lh = backdropLayer.getHeight();
        if (lw < 16 || lh < 16) return;
        lastBackdropAttemptMs = SystemClock.uptimeMillis();

        int bw = Math.max(8, Math.round(lw * BACKDROP_SCALE));
        int bh = Math.max(8, Math.round(lh * BACKDROP_SCALE));
        int backIdx = activeBackdropIndex ^ 1;
        Bitmap backBmp = backdropBuffers[backIdx];
        Canvas backCanvas = backdropCanvases[backIdx];
        if (backBmp == null || backBmp.isRecycled() || backBmp.getWidth() != bw || backBmp.getHeight() != bh) {
            if (backBmp != null && !backBmp.isRecycled()) backBmp.recycle();
            backBmp = Bitmap.createBitmap(bw, bh, Bitmap.Config.ARGB_8888);
            backCanvas = new Canvas(backBmp);
            backdropBuffers[backIdx] = backBmp;
            backdropCanvases[backIdx] = backCanvas;
        }

        boolean captured = false;
        try {
            final int checkpoint = backCanvas.save();
            try {
                backCanvas.scale((float) bw / lw, (float) bh / lh);
                backdropView.draw(backCanvas);
                if (webContainer != null && webContainer.getWidth() > 0 && webContainer.getHeight() > 0) {
                    webContainer.draw(backCanvas);
                }
            } finally {
                backCanvas.restoreToCount(checkpoint);
            }
            backBmp.prepareToDraw();
            activeBackdropIndex = backIdx;
            captured = true;
        } catch (RuntimeException ignored) {
            // Safe fallback if a hardware layer rejects software canvas capture.
        }
        if (!captured) return;
        dockCropView = null; // The newer full frame wins until another crop succeeds.

        if (loadingPlaceholderCard != null && loadingPlaceholderHost != null
                && loadingPlaceholderHost.getVisibility() == View.VISIBLE) {
            loadingPlaceholderCard.invalidate();
        }
        if (bottomDock != null) bottomDock.invalidate();
        if (errorOverlay != null && errorOverlay.getVisibility() == View.VISIBLE) {
            errorCard.invalidate();
        }
        if (omniboxOverlay != null && omniboxOverlay.getVisibility() == View.VISIBLE) {
            omniboxCard.invalidate();
        }
        if (tabSwitcherOverlay != null && tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            tabSwitcherCard.invalidate();
        }
        if (toolsOverlay != null && toolsOverlay.getVisibility() == View.VISIBLE) {
            toolsCard.invalidate();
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
        if (mediaPreview != null && mediaPreview.isOpen()) {
            if (!mediaPreview.closeControlsIfOpen()) closeMediaPreview();
            return true;
        }
        if (settingsOverlay.getVisibility() == View.VISIBLE) {
            hideSettings();
            return true;
        }
        if (toolsOverlay.getVisibility() == View.VISIBLE) {
            hideTools();
            return true;
        }
        if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            hideTabSwitcher();
            return true;
        }
        if (omniboxOverlay.getVisibility() == View.VISIBLE) {
            hideOmnibox();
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

    private void openLauncherPortalHome() {
        String home = prefs.getPortalHomeUrl();
        TabModel.Tab target = tabModel.openHomeTab(home, getString(R.string.new_tab_title));
        if (target == null) {
            Toast.makeText(this, R.string.launcher_portal_home_tab_limit, Toast.LENGTH_SHORT).show();
            return;
        }
        closeMediaPreview();
        hideAllPanes(null);
        WebView page = webViews.get(target.id);
        if (page != null && target.errorKind == TabModel.ErrorKind.NONE) {
            PortalUriPolicy.Evaluation visible = PortalUriPolicy.evaluate(page.getUrl(), prefs.getPortalOrigin());
            if (visible.isAllowed() && home.equals(visible.normalizedUrl)) {
                showActiveTab();
                refreshChrome();
                scheduleBackdropCapture(32);
                return;
            }
        }
        navigateTab(target.id, home, false);
    }

    private boolean deferColdIncomingIntent(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return false;
        }
        Uri data = intent.getData();
        if (data == null) return false;
        String raw = data.toString();
        TabModel.Tab target = tabModel.getActiveTab();
        if (target == null) return false;
        hideAllPanes(null);
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(raw, prefs.getPortalOrigin());
        if (!ev.isAllowed()) {
            pendingInitialUrl = null;
            recordPolicyBlock(target.id, ev);
        } else {
            tabModel.clearError(target.id);
            tabModel.updateCommitted(target.id, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
            pendingInitialUrl = ev.normalizedUrl;
        }
        return true;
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
        hideAllPanes(null);
        navigateTab(target.id, raw, false);
        return true;
    }

    private void buildUi() {
        root = new FrameLayout(this);
        root.setFitsSystemWindows(false);

        // 100% edge-to-edge top-to-bottom living wallpaper + WebView layer behind system bars & cutout
        backdropLayer = new FrameLayout(this);
        backdropView = new MiOSBackdropView(this, tokens);
        // This activity shares the UI thread with WebView. Simulate at most ~15 fps on
        // the existing wallpaper View, and freeze its field during browser touch/scroll.
        backdropView.setAnimationFrameIntervalMs(67);
        webContainer = new FrameLayout(this);
        buildLoadingPlaceholder();
        backdropLayer.addView(backdropView, matchParent());
        backdropLayer.addView(webContainer, matchParent());
        backdropLayer.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            if (r - l != or - ol || b - t != ob - ot) {
                scheduleBackdropCapture(32);
            }
        });
        root.addView(backdropLayer, matchParent());
        // Sibling outside backdropLayer so captureBackdropNow() never self-captures the loading card.
        root.addView(loadingPlaceholderHost, matchParent());
        mediaPreview = new PortalMediaPreview(this, tokens, this::invalidateMediaDock);
        root.addView(mediaPreview, matchParent()); // The normal dock and sheets stay above the native preview.

        // Bottom-bar-ONLY chrome overlay (no top bar, no stacked bottom rows)
        chromeOverlay = new LinearLayout(this);
        chromeOverlay.setOrientation(LinearLayout.VERTICAL);

        FrameLayout middleHost = new FrameLayout(this);
        middleHost.addView(buildErrorOverlay(), matchParent());

        // Single 56dp floating crystal bottom dock matching MiOS Desktop Shell / Portal specs
        bottomDockWrap = new FrameLayout(this);
        bottomDock = new FrameLayout(this);
        bottomDock.addOnLayoutChangeListener((view, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom) -> {
            if (left != oldLeft || top != oldTop || right != oldRight || bottom != oldBottom) dockCropView = null;
        });

        dockRow = new LinearLayout(this);
        dockRow.setOrientation(LinearLayout.HORIZONTAL);
        dockRow.setGravity(Gravity.CENTER_VERTICAL);

        backBtn = makeIconButton(getString(R.string.action_back), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t == null) return;
            WebView wv = webViews.get(t.id);
            if (wv != null && wv.canGoBack()) {
                tabModel.clearError(t.id);
                wv.goBack();
                refreshChrome();
            } else if (this instanceof TerminalPortalActivity) {
                finish();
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

        // Compact clickable Address/Origin + Security + Reload/Stop pill inside the 56dp dock
        omniboxPill = new LinearLayout(this);
        omniboxPill.setOrientation(LinearLayout.HORIZONTAL);
        omniboxPill.setGravity(Gravity.CENTER_VERTICAL);
        omniboxPill.setClickable(true);
        omniboxPill.setFocusable(true);
        styleTvFocus(omniboxPill);
        omniboxPill.setOnClickListener(v -> showOmnibox());

        securityIcon = new ImageView(this);
        securityIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        securityIcon.setContentDescription(getString(R.string.badge_https));

        omniboxLabel = new TextView(this);
        omniboxLabel.setSingleLine(true);
        omniboxLabel.setEllipsize(TextUtils.TruncateAt.END);
        omniboxLabel.setGravity(Gravity.CENTER_VERTICAL);
        omniboxLabel.setHint(R.string.address_hint);

        reloadStopBtn = makeIconButton(getString(R.string.action_reload), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t == null) return;
            WebView wv = webViews.get(t.id);
            if (t.isLoading && wv != null) {
                clearFirstPaintWatch(wv);
                wv.stopLoading();
                t.isLoading = false;
                refreshChrome();
            } else if (t.errorKind != TabModel.ErrorKind.NONE) {
                retryActiveTab();
            } else if (wv != null) {
                wv.reload();
            }
        });

        omniboxPill.addView(securityIcon);
        omniboxPill.addView(omniboxLabel, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        omniboxPill.addView(reloadStopBtn);

        tabsBtn = makeIconButton(getString(R.string.action_tabs), v -> {
            if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
                hideTabSwitcher();
            } else {
                showTabSwitcher();
            }
        });
        toolsBtn = makeIconButton(getString(R.string.action_tools), v -> {
            if (toolsOverlay.getVisibility() == View.VISIBLE) {
                hideTools();
            } else {
                showTools();
            }
        });
        dockRow.addView(backBtn);
        dockRow.addView(omniboxPill);
        dockRow.addView(tabsBtn);
        dockRow.addView(toolsBtn);

        progressBar = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        progressBar.setMax(100);
        progressBar.setVisibility(View.GONE);

        bottomDock.addView(dockRow, matchParent());
        mediaDockRow = mediaPreview.getDockRow();
        bottomDock.addView(mediaDockRow, matchParent());
        FrameLayout.LayoutParams progLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, Math.max(1, Math.round(tokens.focusWidthPx)), Gravity.BOTTOM);
        progLp.setMarginStart(Math.round(tokens.cornerRadiusSmPx));
        progLp.setMarginEnd(Math.round(tokens.cornerRadiusSmPx));
        bottomDock.addView(progressBar, progLp);

        FrameLayout.LayoutParams dockWrapLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, tokens.dockHeightPx, Gravity.CENTER_HORIZONTAL);
        bottomDockWrap.addView(bottomDock, dockWrapLp);

        chromeOverlay.addView(middleHost, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        chromeOverlay.addView(bottomDockWrap, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        root.addView(chromeOverlay, matchParent());
        if (DesktopPip.supported(this)) {
            TextView pip = new TextView(this);
            pip.setText(R.string.desktop_pip);
            pip.setContentDescription(getString(R.string.desktop_pip_description));
            pip.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            pip.setGravity(Gravity.CENTER);
            pip.setFocusable(true);
            root.addView(pip);
            desktopPip = new DesktopPip(this, root, webContainer, chromeOverlay, pip);
            desktopPip.place(insetTop, insetRight, tokens);
        }
        root.addView(buildOmniboxOverlay(), matchParent());
        root.addView(buildTabSwitcherOverlay(), matchParent());
        root.addView(buildToolsOverlay(), matchParent());
        root.addView(buildSettingsOverlay(), matchParent());
        setContentView(root);
    }

    private void buildLoadingPlaceholder() {
        loadingPlaceholderHost = new FrameLayout(this);
        loadingPlaceholderHost.setClickable(false);
        loadingPlaceholderHost.setFocusable(false);

        loadingPlaceholderCard = new LinearLayout(this);
        loadingPlaceholderCard.setOrientation(LinearLayout.VERTICAL);
        loadingPlaceholderCard.setGravity(Gravity.CENTER_HORIZONTAL);

        loadingPlaceholderIcon = new ImageView(this);
        loadingPlaceholderIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        loadingPlaceholderIcon.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.accent));

        loadingPlaceholderTitle = new TextView(this);
        loadingPlaceholderTitle.setText(R.string.loading_engine_title);
        loadingPlaceholderTitle.setTypeface(Typeface.DEFAULT_BOLD);
        loadingPlaceholderTitle.setGravity(Gravity.CENTER);

        loadingPlaceholderDetail = new TextView(this);
        loadingPlaceholderDetail.setText(R.string.loading_engine_detail);
        loadingPlaceholderDetail.setGravity(Gravity.CENTER);

        loadingPlaceholderSpinner = new ProgressBar(this, null, android.R.attr.progressBarStyleSmall);
        loadingPlaceholderSpinner.setIndeterminate(true);

        loadingPlaceholderCard.addView(loadingPlaceholderIcon);
        loadingPlaceholderCard.addView(loadingPlaceholderTitle,
                new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        loadingPlaceholderCard.addView(loadingPlaceholderDetail,
                new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        loadingPlaceholderCard.addView(loadingPlaceholderSpinner);
        loadingPlaceholderRetry = new TextView(this);
        loadingPlaceholderRetry.setText(R.string.action_retry);
        loadingPlaceholderRetry.setGravity(Gravity.CENTER);
        loadingPlaceholderRetry.setFocusable(true);
        loadingPlaceholderRetry.setOnClickListener(v -> {
            TabModel.Tab active = tabModel.getActiveTab();
            if (active == null || !showSlowFirstPaintRetry(active)) return;
            String originalGetUrl = firstPaintGetUrl;
            WebView view = firstPaintView;
            clearFirstPaintWatch(view);
            view.stopLoading();
            // Explicitly replay the operator's Portal home GET, never WebView.reload() on a form.
            navigateTab(active.id, originalGetUrl, false);
        });
        loadingPlaceholderRetry.setVisibility(View.GONE);
        loadingPlaceholderCard.addView(loadingPlaceholderRetry);

        FrameLayout.LayoutParams cardLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER);
        loadingPlaceholderHost.addView(loadingPlaceholderCard, cardLp);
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
        editAddrBtn = makePillButton(getString(R.string.action_edit_address), v -> showOmnibox());
        errorHomeBtn = makePillButton(getString(R.string.action_home), v -> {
            TabModel.Tab t = tabModel.getActiveTab();
            if (t != null) navigateTab(t.id, prefs.getPortalHomeUrl(), false);
        });
        errorMeshPresetBtn = makePillButton(getString(R.string.preset_mesh_portal), v -> applyMeshPortalPreset(true));
        errorMeshPresetBtn.setEllipsize(TextUtils.TruncateAt.END);
        if (!PortalUriPolicy.evaluate(getString(R.string.mesh_portal_url), null).isAllowed())
            errorMeshPresetBtn.setVisibility(View.GONE);

        actions.addView(retryBtn);
        actions.addView(editAddrBtn);

        errorCard.addView(errorIcon);
        errorCard.addView(errorTitle);
        errorCard.addView(errorDetail);
        errorCard.addView(errorUrl);
        errorCard.addView(actions);
        errorCard.addView(errorHomeBtn);
        errorCard.addView(errorMeshPresetBtn);

        errorOverlay.addView(errorCard, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return errorOverlay;
    }

    private FrameLayout buildOmniboxOverlay() {
        omniboxOverlay = new FrameLayout(this);
        omniboxOverlay.setVisibility(View.GONE);
        omniboxOverlay.setClickable(true);
        omniboxOverlay.setOnClickListener(v -> hideOmnibox());

        omniboxCard = new LinearLayout(this);
        omniboxCard.setOrientation(LinearLayout.VERTICAL);
        omniboxCard.setClickable(true);

        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        omniboxPaneTitle = new TextView(this);
        omniboxPaneTitle.setText(R.string.omnibox_title);
        omniboxPaneTitle.setTypeface(Typeface.DEFAULT_BOLD);

        originBadge = new TextView(this);
        originBadge.setSingleLine(true);
        originBadge.setTypeface(Typeface.DEFAULT_BOLD);
        originBadge.setGravity(Gravity.CENTER);

        header.addView(omniboxPaneTitle, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        header.addView(originBadge);

        addressField = new EditText(this);
        addressField.setSingleLine(true);
        addressField.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        addressField.setImeOptions(EditorInfo.IME_ACTION_GO);
        addressField.setHint(R.string.address_hint);
        addressField.setSelectAllOnFocus(true);
        addressField.setOnEditorActionListener((v, actionId, event) -> {
            if (actionId == EditorInfo.IME_ACTION_GO
                    || (event != null && event.getKeyCode() == KeyEvent.KEYCODE_ENTER
                    && event.getAction() == KeyEvent.ACTION_DOWN)) {
                submitAddress();
                return true;
            }
            return false;
        });

        LinearLayout actions = new LinearLayout(this);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.END);

        omniboxHomeBtn = makePillButton(getString(R.string.action_home), v -> {
            hideOmnibox();
            TabModel.Tab t = tabModel.getActiveTab();
            if (t != null) navigateTab(t.id, prefs.getPortalHomeUrl(), false);
        });
        omniboxCancelBtn = makePillButton(getString(R.string.action_cancel), v -> hideOmnibox());
        omniboxGoBtn = makePillButton(getString(R.string.action_go), v -> submitAddress());

        actions.addView(omniboxHomeBtn);
        actions.addView(omniboxCancelBtn);
        actions.addView(omniboxGoBtn);

        omniboxCard.addView(header);
        omniboxCard.addView(addressField);
        omniboxCard.addView(actions);

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM);
        omniboxOverlay.addView(omniboxCard, lp);
        return omniboxOverlay;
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

    private FrameLayout buildToolsOverlay() {
        toolsOverlay = new FrameLayout(this);
        toolsOverlay.setVisibility(View.GONE);
        toolsOverlay.setClickable(true);
        toolsOverlay.setOnClickListener(v -> hideTools());

        toolsCard = new LinearLayout(this);
        toolsCard.setOrientation(LinearLayout.VERTICAL);
        toolsCard.setClickable(true);

        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        toolsTitle = new TextView(this);
        toolsTitle.setText(R.string.tools_title);
        toolsTitle.setTypeface(Typeface.DEFAULT_BOLD);
        toolsDoneBtn = makePillButton(getString(R.string.action_done), v -> hideTools());

        header.addView(toolsTitle, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        header.addView(toolsDoneBtn);

        LinearLayout quickRow = new LinearLayout(this);
        quickRow.setOrientation(LinearLayout.HORIZONTAL);
        quickRow.setGravity(Gravity.CENTER);
        toolsLauncherBtn = makePillButton(getString(this instanceof TerminalPortalActivity
                ? R.string.return_to_terminal : R.string.action_mios_home), v -> {
            if (this instanceof TerminalPortalActivity) {
                finish();
                return;
            }
            if (BuildConfig.MIOS_TV_BROWSER) return;
            if (BuildConfig.MIOS_APP_ONLY) return;
            hideTools();
            Intent home = new Intent(this, HomeLauncherActivity.class);
            home.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP);
            startActivity(home);
        });
        toolsHomeBtn = makePillButton(getString(R.string.action_home), v -> {
            hideTools();
            aiModeActive = false;
            updateAgentGlowState();
            updateLivingPulseSchedule();
            TabModel.Tab t = tabModel.getActiveTab();
            if (t != null) navigateTab(t.id, prefs.getPortalHomeUrl(), false);
        });
        toolsAiChatBtn = makePillButton(getString(R.string.tools_ai_chat), v -> {
            hideTools();
            aiModeActive = true;
            updateAgentGlowState();
            updateLivingPulseSchedule();
            TabModel.Tab t = tabModel.getActiveTab();
            if (t != null) {
                String aiUrl = prefs.getPortalHomeUrl().replaceFirst("/+$", "") + "/?mode=ai";
                navigateTab(t.id, aiUrl, false);
            }
        });
        quickRow.addView(toolsHomeBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        quickRow.addView(toolsAiChatBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        toolsBookmarkToggleBtn = makePillButton(getString(R.string.tools_bookmark_add), v -> {
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null && !active.url.isEmpty()) {
                prefs.toggleBookmark(active.url);
                rebuildToolsPane();
            }
        });

        ScrollView scroll = new ScrollView(this);
        LinearLayout body = new LinearLayout(this);
        body.setOrientation(LinearLayout.VERTICAL);

        toolsBookmarksHeading = new TextView(this);
        toolsBookmarksHeading.setText(R.string.tools_bookmarks_label);
        toolsBookmarksHeading.setTypeface(Typeface.DEFAULT_BOLD);
        toolsBookmarksContainer = new LinearLayout(this);
        toolsBookmarksContainer.setOrientation(LinearLayout.VERTICAL);

        toolsHistoryHeading = new TextView(this);
        toolsHistoryHeading.setText(R.string.tools_history_label);
        toolsHistoryHeading.setTypeface(Typeface.DEFAULT_BOLD);
        toolsHistoryContainer = new LinearLayout(this);
        toolsHistoryContainer.setOrientation(LinearLayout.VERTICAL);

        // Keep this in the scrollable section so short split-screen windows can reach it.
        toolsTerminalBtn = makePillButton(getString(R.string.tools_terminal_beside), v -> openTerminalBesidePortal());
        toolsTerminalBtn.setVisibility(View.GONE);
        body.addView(toolsTerminalBtn, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        toolsVpnBtn = makePillButton(getString(R.string.tools_tailscale_boot), v -> showVpnSetup());
        toolsVpnBtn.setVisibility(BuildConfig.MIOS_APP_ONLY || BuildConfig.MIOS_TV_BROWSER
                ? View.GONE : View.VISIBLE);
        body.addView(toolsVpnBtn, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        body.addView(toolsBookmarksHeading);
        body.addView(toolsBookmarksContainer);
        body.addView(toolsHistoryHeading);
        body.addView(toolsHistoryContainer);
        scroll.addView(body, new ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        toolsCard.addView(header);
        toolsCard.addView(toolsLauncherBtn);
        if (BuildConfig.MIOS_TV_BROWSER) toolsLauncherBtn.setVisibility(View.GONE);
        if (BuildConfig.MIOS_APP_ONLY) toolsLauncherBtn.setVisibility(View.GONE);
        toolsCard.addView(makePillButton(getString(R.string.portal_media_title), v -> {
            hideTools();
            mediaPreview.setForeground(resumed && hasWindowFocus());
            mediaPreview.show();
        }));
        toolsCard.addView(quickRow);
        LinearLayout navigationActions = new LinearLayout(this);
        toolsForwardBtn = makePillButton(getString(R.string.action_forward), v -> {
            hideTools();
            forwardBtn.performClick();
        });
        toolsReloadBtn = makePillButton(getString(R.string.action_reload), v -> {
            hideTools();
            reloadStopBtn.performClick();
        });
        toolsSettingsBtn = makePillButton(getString(R.string.action_settings), v -> {
            hideTools();
            showSettings();
        });
        for (TextView action : new TextView[]{toolsForwardBtn, toolsReloadBtn, toolsSettingsBtn}) {
            navigationActions.addView(action, new LinearLayout.LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        }
        toolsCard.addView(navigationActions);
        toolsCard.addView(toolsBookmarkToggleBtn);
        toolsCard.addView(scroll, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
        toolsOverlay.addView(toolsCard, lp);
        return toolsOverlay;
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

        settingsMeshPresetBtn = makePillButton(getString(R.string.preset_mesh_portal), v -> applyMeshPortalPreset(true));
        settingsMeshPresetBtn.setEllipsize(TextUtils.TruncateAt.END);
        if (!PortalUriPolicy.evaluate(getString(R.string.mesh_portal_url), null).isAllowed())
            settingsMeshPresetBtn.setVisibility(View.GONE);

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
            applyReducedTransparency(isChecked);
        });
        glassRow.addView(glassLabel, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        glassRow.addView(reducedTransparencySwitch);

        TextView clearBtn = makePillButton(getString(R.string.settings_clear_data), v -> {
            CookieManager.getInstance().removeAllCookies(null);
            CookieManager.getInstance().flush();
            WebStorage.getInstance().deleteAllData();
            prefs.clearBookmarks();
            prefs.clearHistory();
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
        settingsCard.addView(settingsMeshPresetBtn);
        settingsCard.addView(settingsError);
        settingsCard.addView(themeLabel);
        settingsCard.addView(themeRow);
        settingsCard.addView(glassRow);
        settingsCard.addView(clearBtn);
        settingsCard.addView(footer);

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM);
        settingsOverlay.addView(settingsCard, lp);
        return settingsOverlay;
    }

    @SuppressWarnings("deprecation")
    private void applyThemeAndGlass() {
        Window window = getWindow();
        if (window != null) {
            window.setStatusBarColor(Color.TRANSPARENT);
            window.setNavigationBarColor(Color.TRANSPARENT);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                window.setStatusBarContrastEnforced(false);
                window.setNavigationBarContrastEnforced(false);
            }
            WindowManager.LayoutParams wlp = window.getAttributes();
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                wlp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
                window.setAttributes(wlp);
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                wlp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
                window.setAttributes(wlp);
            }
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
            applyWindowBlur(anyPaneVisible());
        }

        backdropView.applyTokens(tokens);
        if (mediaPreview != null) mediaPreview.applyGlassTokens(tokens);
        int edge = Math.round(tokens.edgeMarginPx);
        int inset = Math.round(tokens.insetPx);
        int gap = tokens.gapPx;
        int pinnedGap = Math.round(tokens.panelPinnedGapPx);
        int focusPx = Math.round(tokens.focusWidthPx);
        int touch = tokens.touchTargetPx;
        int controlW = tokens.controlHeightPx; // 38dp SSOT control width so 5 buttons + omnibox fit cleanly in 412dp
        int padVert = Math.round((tokens.fieldHeightPx - tokens.compactHeightPx * 0.6f) * 0.5f);
        float scrimAlpha = tokens.shellScrimPct / 100f;

        // Single 56dp floating glass bottom dock (edge_margin_px = 8dp, inset_px = 6dp, corner = 28dp)
        bottomDockWrap.setPadding(edge, pinnedGap * 2, edge, edge);
        int screenW = getResources().getDisplayMetrics().widthPixels;
        int maxDockW = tokens.topWidthPx; // 640dp [theme.shell].top_width_px
        FrameLayout.LayoutParams dockLp = (FrameLayout.LayoutParams) bottomDock.getLayoutParams();
        dockLp.width = screenW > maxDockW + edge * 2 ? maxDockW : ViewGroup.LayoutParams.MATCH_PARENT;
        dockLp.height = tokens.dockHeightPx;
        dockLp.gravity = Gravity.CENTER_HORIZONTAL;
        bottomDock.setLayoutParams(dockLp);
        bottomDock.setBackground(new MiOSGlassLayerDrawable(
                bottomDock, root, tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusPx, dockBackdrop));
        bottomDock.setPadding(inset, 0, inset, 0);
        applyHostedDockInk();

        // Concentric inner pill radius = 28dp - 6dp = 22dp (mios_corner_radius_sm)
        omniboxPill.setBackground(new MiOSGlassDrawable(
                tokens, MiOSGlassDrawable.Variant.SUBTLE, tokens.cornerRadiusSmPx, false));
        omniboxPill.setPadding(pinnedGap * 2, 0, pinnedGap, 0);
        LinearLayout.LayoutParams omniLp = new LinearLayout.LayoutParams(0, tokens.fieldHeightPx, 1f);
        omniLp.setMarginStart(pinnedGap);
        omniLp.setMarginEnd(pinnedGap);
        omniboxPill.setLayoutParams(omniLp);

        LinearLayout.LayoutParams secLp = new LinearLayout.LayoutParams(tokens.topHeightPx, tokens.fieldHeightPx);
        securityIcon.setLayoutParams(secLp);
        securityIcon.setPadding(inset, padVert, pinnedGap, padVert);

        omniboxLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        omniboxLabel.setTextColor(tokens.textPrimary);
        omniboxLabel.setHintTextColor(tokens.textSecondary);
        omniboxLabel.setPadding(pinnedGap, 0, pinnedGap, 0);

        progressBar.getProgressDrawable().setColorFilter(
                tokens.accent, android.graphics.PorterDuff.Mode.SRC_IN);

        int iconPadX = Math.max(inset, (controlW - Math.round(tokens.portalRadiusPx)) / 2);
        int iconPadY = Math.max(inset, (touch - Math.round(tokens.portalRadiusPx)) / 2);
        for (ImageButton btn : new ImageButton[]{backBtn, forwardBtn, tabsBtn, toolsBtn}) {
            btn.setMinimumWidth(controlW);
            btn.setMinimumHeight(touch);
            btn.setBackgroundColor(Color.TRANSPARENT);
            LinearLayout.LayoutParams blp = new LinearLayout.LayoutParams(controlW, touch);
            btn.setLayoutParams(blp);
            btn.setPadding(iconPadX, iconPadY, iconPadX, iconPadY);
        }
        toolsGlowDrawable = BrowserChromeIcons.agentGlowRing(tokens, tokens.cornerRadiusSmPx);
        toolsBtn.setBackground(toolsGlowDrawable);
        updateAgentGlowState();
        int reloadW = tokens.rowHeightPx; // 36dp [theme.portal_style].row_px
        int reloadPadX = Math.max(inset, (reloadW - Math.round(tokens.portalRadiusPx)) / 2);
        reloadStopBtn.setMinimumWidth(reloadW);
        reloadStopBtn.setMinimumHeight(tokens.fieldHeightPx);
        reloadStopBtn.setBackgroundColor(Color.TRANSPARENT);
        reloadStopBtn.setLayoutParams(new LinearLayout.LayoutParams(reloadW, tokens.fieldHeightPx));
        reloadStopBtn.setPadding(reloadPadX, padVert, reloadPadX, padVert);

        backBtn.setImageDrawable(applicationGlyph(R.drawable.portal_glyph_back));
        forwardBtn.setImageDrawable(applicationGlyph(R.drawable.portal_glyph_forward));
        toolsBtn.setImageDrawable(applicationGlyph(R.drawable.portal_glyph_menu));

        // Lightweight frosted glass loading placeholder shown while WebView initializes
        if (loadingPlaceholderCard != null) {
            int phPadH = Math.round(tokens.portalRadiusPx + tokens.insetPx);
            int phPadV = Math.round(tokens.portalRadiusPx);
            int screenWPh = getResources().getDisplayMetrics().widthPixels;
            int phCardW = Math.min(Math.max(tokens.dp(220f), screenWPh - gap * 4), tokens.dp(320f));
            FrameLayout.LayoutParams phCardLp = (FrameLayout.LayoutParams) loadingPlaceholderCard.getLayoutParams();
            phCardLp.width = phCardW;
            phCardLp.height = ViewGroup.LayoutParams.WRAP_CONTENT;
            phCardLp.gravity = Gravity.CENTER;
            loadingPlaceholderCard.setLayoutParams(phCardLp);
            loadingPlaceholderCard.setBackground(new MiOSGlassLayerDrawable(
                    loadingPlaceholderCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
            loadingPlaceholderCard.setPadding(phPadH, phPadV, phPadH, phPadV);
            LinearLayout.LayoutParams phIconLp = new LinearLayout.LayoutParams(tokens.heroPx, tokens.heroPx);
            phIconLp.bottomMargin = edge;
            loadingPlaceholderIcon.setLayoutParams(phIconLp);
            loadingPlaceholderIcon.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.accent));
            loadingPlaceholderTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsLgSp);
            loadingPlaceholderTitle.setTextColor(tokens.textPrimary);
            loadingPlaceholderDetail.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            loadingPlaceholderDetail.setTextColor(tokens.textSecondary);
            loadingPlaceholderDetail.setPadding(0, pinnedGap * 2, 0, edge);
            stylePill(loadingPlaceholderRetry, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
            if (loadingPlaceholderSpinner.getIndeterminateDrawable() != null) {
                loadingPlaceholderSpinner.getIndeterminateDrawable().setColorFilter(
                        tokens.accent, android.graphics.PorterDuff.Mode.SRC_IN);
            }
        }

        // Recoverable live-glass error card
        errorOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        errorOverlay.setPadding(gap, gap, gap, gap);
        errorCard.setBackground(new MiOSGlassLayerDrawable(
                errorCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        int cardPadLg = Math.round(tokens.portalRadiusPx);
        errorCard.setPadding(cardPadLg, cardPadLg, cardPadLg, cardPadLg);
        LinearLayout.LayoutParams errIconLp = new LinearLayout.LayoutParams(tokens.heroPx, tokens.heroPx);
        errIconLp.bottomMargin = inset * 2;
        errorIcon.setLayoutParams(errIconLp);
        errorTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsLgSp);
        errorTitle.setTextColor(tokens.textPrimary);
        errorDetail.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        errorDetail.setTextColor(tokens.textSecondary);
        errorDetail.setPadding(0, edge, 0, edge);
        errorUrl.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
        errorUrl.setTextColor(tokens.textSecondary);
        errorUrl.setPadding(0, 0, 0, Math.round(tokens.shadowYPx));

        stylePill(retryBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
        stylePill(editAddrBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        stylePill(errorHomeBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        LinearLayout.LayoutParams homeErrLp = (LinearLayout.LayoutParams) errorHomeBtn.getLayoutParams();
        homeErrLp.topMargin = edge;
        errorHomeBtn.setLayoutParams(homeErrLp);
        stylePill(errorMeshPresetBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        errorMeshPresetBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        LinearLayout.LayoutParams meshErrLp = (LinearLayout.LayoutParams) errorMeshPresetBtn.getLayoutParams();
        meshErrLp.width = ViewGroup.LayoutParams.MATCH_PARENT;
        meshErrLp.topMargin = edge;
        errorMeshPresetBtn.setLayoutParams(meshErrLp);

        // Floating Glass Omnibox / Address Pane
        int cardPadVert = edge + inset;
        omniboxOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        omniboxCard.setBackground(new MiOSGlassLayerDrawable(
                omniboxCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        omniboxCard.setPadding(gap, gap, gap, gap);
        omniboxPaneTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        omniboxPaneTitle.setTextColor(tokens.textPrimary);
        originBadge.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
        originBadge.setPadding(edge, focusPx + 1, edge, focusPx + 1);
        addressField.setTextColor(tokens.textPrimary);
        addressField.setHintTextColor(tokens.textSecondary);
        addressField.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        addressField.setBackground(new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusSmPx, false));
        addressField.setPadding(inset * 2, edge + focusPx, inset * 2, edge + focusPx);
        addressField.setMinimumHeight(touch);
        LinearLayout.LayoutParams addrFieldLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        addrFieldLp.topMargin = inset * 2;
        addrFieldLp.bottomMargin = inset * 2;
        addressField.setLayoutParams(addrFieldLp);
        stylePill(omniboxHomeBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        stylePill(omniboxCancelBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        stylePill(omniboxGoBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);

        // Floating Glass Tabs Pane
        tabSwitcherOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        tabSwitcherCard.setBackground(new MiOSGlassLayerDrawable(
                tabSwitcherCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        tabSwitcherCard.setPadding(gap, cardPadVert, gap, cardPadVert);
        tabSwitcherTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        tabSwitcherTitle.setTextColor(tokens.textPrimary);
        stylePill(tabNewBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
        stylePill(tabDoneBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);

        // Floating Glass Tools Pane (Portal Home, AI Mode, Bookmarks, History)
        toolsOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        toolsCard.setBackground(new MiOSGlassLayerDrawable(
                toolsCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        toolsCard.setPadding(gap, cardPadVert, gap, cardPadVert);
        toolsTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        toolsTitle.setTextColor(tokens.textPrimary);
        stylePill(toolsDoneBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        stylePill(toolsLauncherBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        stylePill(toolsTerminalBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        stylePill(toolsVpnBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        LinearLayout.LayoutParams vpnLp = (LinearLayout.LayoutParams) toolsVpnBtn.getLayoutParams();
        vpnLp.topMargin = edge;
        toolsVpnBtn.setLayoutParams(vpnLp);
        LinearLayout.LayoutParams launcherToolLp = (LinearLayout.LayoutParams) toolsLauncherBtn.getLayoutParams();
        launcherToolLp.width = ViewGroup.LayoutParams.MATCH_PARENT;
        launcherToolLp.topMargin = edge;
        launcherToolLp.bottomMargin = edge;
        toolsLauncherBtn.setLayoutParams(launcherToolLp);
        stylePill(toolsHomeBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
        stylePill(toolsAiChatBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        for (TextView action : new TextView[]{toolsForwardBtn, toolsReloadBtn, toolsSettingsBtn}) {
            stylePill(action, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        }
        stylePill(toolsBookmarkToggleBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        LinearLayout.LayoutParams bmkToggleLp = (LinearLayout.LayoutParams) toolsBookmarkToggleBtn.getLayoutParams();
        bmkToggleLp.topMargin = edge;
        bmkToggleLp.bottomMargin = edge;
        toolsBookmarkToggleBtn.setLayoutParams(bmkToggleLp);
        toolsBookmarksHeading.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        toolsBookmarksHeading.setTextColor(tokens.textSecondary);
        toolsBookmarksHeading.setPadding(0, edge, 0, pinnedGap * 2);
        toolsHistoryHeading.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        toolsHistoryHeading.setTextColor(tokens.textSecondary);
        toolsHistoryHeading.setPadding(0, inset * 2, 0, pinnedGap * 2);

        // Floating Glass Settings Pane
        settingsOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        settingsCard.setBackground(new MiOSGlassLayerDrawable(
                settingsCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        settingsCard.setPadding(cardPadLg, gap + pinnedGap, cardPadLg, gap + pinnedGap);
        TextView sTitle = settingsCard.findViewWithTag("settings_title");
        sTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        sTitle.setTextColor(tokens.textPrimary);
        sTitle.setPadding(0, 0, 0, inset * 2);
        for (int i = 0; i < settingsCard.getChildCount(); i++) {
            View child = settingsCard.getChildAt(i);
            if ("settings_label".equals(child.getTag()) && child instanceof TextView) {
                ((TextView) child).setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
                ((TextView) child).setTextColor(tokens.textSecondary);
                child.setPadding(0, edge + focusPx, 0, pinnedGap * 2);
            }
        }
        settingsUrlInput.setTextColor(tokens.textPrimary);
        settingsUrlInput.setHintTextColor(tokens.textSecondary);
        settingsUrlInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        settingsUrlInput.setBackground(new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusSmPx, false));
        settingsUrlInput.setPadding(inset * 2, edge + focusPx, inset * 2, edge + focusPx);
        settingsUrlInput.setMinimumHeight(touch);
        stylePill(settingsMeshPresetBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary);
        settingsMeshPresetBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        LinearLayout.LayoutParams meshSetLp = (LinearLayout.LayoutParams) settingsMeshPresetBtn.getLayoutParams();
        meshSetLp.width = ViewGroup.LayoutParams.MATCH_PARENT;
        meshSetLp.topMargin = edge;
        settingsMeshPresetBtn.setLayoutParams(meshSetLp);
        settingsError.setTextColor(tokens.error);
        settingsError.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);

        updateThemeButtons();
        View danger = settingsCard.findViewWithTag("danger_btn");
        if (danger instanceof TextView) {
            stylePill((TextView) danger, MiOSGlassDrawable.Variant.DANGER, tokens.error);
            LinearLayout.LayoutParams dlp = (LinearLayout.LayoutParams) danger.getLayoutParams();
            dlp.topMargin = inset * 2;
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

        applyOverlayInsets();
        // Keep WebView transparent when empty so living wallpaper glows through, tinted otherwise
        webContainer.setBackgroundColor(Color.TRANSPARENT);
    }

    private void stylePill(TextView tv, MiOSGlassDrawable.Variant variant, int textColor) {
        int padH = Math.round(tokens.edgeMarginPx + tokens.insetPx);
        int padV = Math.round(tokens.edgeMarginPx);
        int gapHalf = Math.round(tokens.panelPinnedGapPx * 2);
        tv.setTextColor(textColor);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        tv.setTypeface(Typeface.DEFAULT_BOLD);
        tv.setGravity(Gravity.CENTER);
        tv.setMinimumHeight(tokens.touchTargetPx);
        tv.setPadding(padH, padV, padH, padV);
        tv.setBackground(new MiOSGlassDrawable(tokens, variant, tokens.cornerRadiusSmPx, false));
        if (tv.getLayoutParams() instanceof LinearLayout.LayoutParams) {
            LinearLayout.LayoutParams lp = (LinearLayout.LayoutParams) tv.getLayoutParams();
            lp.setMarginStart(gapHalf);
            lp.setMarginEnd(gapHalf);
            tv.setLayoutParams(lp);
        }
    }

    @SuppressWarnings("deprecation")
    private void setupInsets() {
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            if (pinningDesktop()) {
                return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                        ? WindowInsets.CONSUMED : insets.consumeSystemWindowInsets();
            }
            boolean keyboardOpen;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                android.graphics.Insets sys = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                android.graphics.Insets ime = insets.getInsets(WindowInsets.Type.ime());
                insetTop = sys.top;
                insetLeft = sys.left;
                insetRight = sys.right;
                keyboardOpen = ime.bottom > sys.bottom;
                insetBottom = Math.max(sys.bottom, ime.bottom);
            } else {
                insetTop = insets.getSystemWindowInsetTop();
                insetLeft = insets.getSystemWindowInsetLeft();
                insetRight = insets.getSystemWindowInsetRight();
                insetBottom = insets.getSystemWindowInsetBottom();
                keyboardOpen = insetBottom > tokens.dp(120f);
            }
            chromeOverlay.setPadding(insetLeft, insetTop, insetRight, insetBottom);
            if (desktopPip != null) desktopPip.place(insetTop, insetRight, tokens);
            // 100% edge-to-edge top-to-bottom WebView canvas behind status bar, cutout, and gesture bar
            webContainer.setPadding(0, 0, 0, keyboardOpen ? insetBottom : 0);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && keyboardOpen) {
                // The container owns the IME. Preserve the actual system bars
                // and cutout for CSS controls, without forwarding the IME twice.
                WindowInsets content = new WindowInsets.Builder(insets)
                        .setInsets(WindowInsets.Type.ime(), android.graphics.Insets.NONE)
                        .setVisible(WindowInsets.Type.ime(), false).build();
                webContainer.dispatchApplyWindowInsets(content);
            } else {
                webContainer.dispatchApplyWindowInsets(insets);
            }
            if (keyboardOpen != imeVisible) {
                imeVisible = keyboardOpen;
                updateDesktopDock();
            }
            // Floating sheets must use the same IME state as the dock.
            applyOverlayInsets();
            updateDesktopDock();
            applyWebSafeAreaInsetsToAll();
            scheduleBackdropCapture(32);
            return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    ? WindowInsets.CONSUMED
                    : insets.consumeSystemWindowInsets();
        });
    }

    private void applyOverlayInsets() {
        if (mediaPreview != null) mediaPreview.setSafeInsets(insetLeft, insetTop, insetRight, insetBottom,
                tokens.dockHeightPx + 2 * Math.round(tokens.edgeMarginPx));
        int sheetMarginX = Math.max(tokens.gapPx, Math.round(tokens.edgeMarginPx + tokens.insetPx));
        int sheetTopPad = Math.max(tokens.gapPx, Math.round(tokens.edgeMarginPx + tokens.insetPx));
        // Pin floating panes cleanly above the 56dp bottom dock when IME is closed
        int dockOffset = imeVisible ? 0 : (tokens.dockHeightPx + Math.round(tokens.edgeMarginPx + tokens.panelPinnedGapPx));
        int sheetBottomPad = insetBottom + dockOffset + Math.round(tokens.edgeMarginPx);

        for (FrameLayout overlay : new FrameLayout[]{tabSwitcherOverlay, toolsOverlay}) {
            if (overlay != null) {
                overlay.setPadding(
                        insetLeft + sheetMarginX,
                        insetTop + sheetTopPad,
                        insetRight + sheetMarginX,
                        sheetBottomPad);
            }
        }
        for (FrameLayout overlay : new FrameLayout[]{omniboxOverlay, settingsOverlay}) {
            if (overlay != null) {
                overlay.setPadding(
                        insetLeft + sheetMarginX,
                        insetTop + tokens.gapPx,
                        insetRight + sheetMarginX,
                        sheetBottomPad);
            }
        }
    }

    private void ensureActiveTabWebViewReady() {
        if (destroyed || isFinishing() || webInitInProgress) return;
        uiHandler.removeCallbacks(deferredWebInitRunnable);
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null) return;
        if (webViews.get(active.id) != null) {
            updateLoadingPlaceholderVisibility(active);
            return;
        }
        if (active.errorKind != TabModel.ErrorKind.NONE) {
            pendingRestoreWebState = null;
            pendingInitialUrl = null;
            updateLoadingPlaceholderVisibility(active);
            return;
        }
        webInitInProgress = true;
        try {
            WebView wv = ensureWebView(active);
            if (pendingRestoreWebState != null) {
                Bundle state = pendingRestoreWebState;
                pendingRestoreWebState = null;
                pendingInitialUrl = null;
                android.webkit.WebBackForwardList history = wv.restoreState(state);
                if (history != null && history.getCurrentItem() != null) {
                    tabCommitted.put(active.id, true);
                    showActiveTab();
                    refreshChrome();
                    return;
                }
                // Android can discard WebView history. Never leave an empty
                // renderer marked committed or replay a sign-in or a form.
                pendingInitialUrl = prefs.getPortalHomeUrl();
            }
            String url = pendingInitialUrl != null ? pendingInitialUrl : active.url;
            pendingInitialUrl = null;
            if (url != null && !url.isEmpty()) {
                PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, prefs.getPortalOrigin());
                if (ev.isAllowed()) {
                    tabModel.clearError(active.id);
                    tabModel.updateCommitted(active.id, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
                    prefs.recordHistory(ev.normalizedUrl);
                    applyOpaqueWebBackdrop(wv, ev.normalizedUrl);
                    watchFirstPaint(wv, active.id, ev.normalizedUrl);
                    wv.loadUrl(ev.normalizedUrl);
                } else {
                    recordPolicyBlock(active.id, ev);
                }
            }
            showActiveTab();
        } finally {
            webInitInProgress = false;
        }
        refreshChrome();
    }

    private void updateLoadingPlaceholderVisibility(TabModel.Tab active) {
        if (loadingPlaceholderHost == null) return;
        boolean show = active != null
                && active.errorKind == TabModel.ErrorKind.NONE
                && (webViews.get(active.id) == null || !tabCommitted.get(active.id));
        loadingPlaceholderHost.setVisibility(show ? View.VISIBLE : View.GONE);
        boolean slow = show && showSlowFirstPaintRetry(active);
        loadingPlaceholderRetry.setVisibility(slow ? View.VISIBLE : View.GONE);
        loadingPlaceholderSpinner.setVisibility(slow ? View.GONE : View.VISIBLE);
        CharSequence detail = getText(slow ? R.string.loading_portal_taking_longer : R.string.loading_engine_detail);
        if (!TextUtils.equals(loadingPlaceholderDetail.getText(), detail)) loadingPlaceholderDetail.setText(detail);
    }

    private boolean showSlowFirstPaintRetry(TabModel.Tab active) {
        return firstPaintSlow && firstPaintView != null && active.id == firstPaintTabId
                && firstPaintView == webViews.get(active.id)
                && active.errorKind == TabModel.ErrorKind.NONE && !tabCommitted.get(active.id)
                && PortalNativeBackdrop.isExactHomeGet(firstPaintGetUrl, active.url, prefs.getPortalOrigin());
    }

    private final Runnable firstPaintWarning = () -> {
        firstPaintSlow = true;
        updateLoadingPlaceholderVisibility(tabModel.getActiveTab());
    };

    private void clearFirstPaintWatch(WebView view) {
        if (view == null || firstPaintView != view) return;
        uiHandler.removeCallbacks(firstPaintWarning);
        firstPaintView = null;
        firstPaintGetUrl = null;
        firstPaintSlow = false;
    }

    private void watchFirstPaint(WebView view, int tabId, String url) {
        clearFirstPaintWatch(firstPaintView);
        if (!PortalNativeBackdrop.isExactHomeGet(url, url, prefs.getPortalOrigin())) return;
        firstPaintView = view;
        firstPaintTabId = tabId;
        firstPaintGetUrl = url;
        uiHandler.postDelayed(firstPaintWarning, PORTAL_FIRST_PAINT_WARNING_MS);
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
            clearNativeWallpaper(victim, false);
            clearFirstPaintWatch(victim);
            victim.destroy();
            webViews.removeAt(evictIdx);
        }

        WebView wv = new PortalSwipeWebView(this, prefs::getPortalOrigin);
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
        // Honor viewport-fit=cover instead of zooming out to an overflowing frame.
        ws.setLoadWithOverviewMode(false);
        ws.setSupportMultipleWindows(true);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            ws.setSafeBrowsingEnabled(true);
        }
        // Isolate cross-origin third-party cookies from the configured Portal session.
        CookieManager.getInstance().setAcceptThirdPartyCookies(wv, false);

        // Do not flash the stock white WebView blank at launch over an exact Portal destination.
        TabModel.Tab tab = tabModel.findById(tabId);
        applyOpaqueWebBackdrop(wv, tab == null ? null : tab.url);
        wv.setOnScrollChangeListener((view, sx, sy, osx, osy) -> {
            deferNativeWallpaperWhileInteracting(wv);
            scheduleScrollDockCapture(wv);
        });
        wv.setOnTouchListener((view, event) -> {
            deferNativeWallpaperWhileInteracting(wv);
            if (event.getActionMasked() == android.view.MotionEvent.ACTION_UP) {
                uiHandler.postDelayed(() -> readHostedDockGlass(wv, true), 125);
            }
            return false;
        });

        wv.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onPermissionRequest(android.webkit.PermissionRequest request) {
                // Native preview never exports its camera/mic to any web origin.
                request.deny();
            }

            @Override
            public void onProgressChanged(WebView view, int newProgress) {
                TabModel.Tab t = tabModel.findById(tabId);
                if (t == null) return;
                t.progress = newProgress;
                t.isLoading = newProgress < 100;
                if (tabId == tabModel.getActiveTabId()) {
                    refreshChrome();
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
                if (request.isForMainFrame() && view == firstPaintView && (!"GET".equals(request.getMethod())
                        || !PortalNativeBackdrop.isExactHomeGet(firstPaintGetUrl, url, prefs.getPortalOrigin()))) {
                    clearFirstPaintWatch(view);
                }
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
                if (pinningDesktop() && tabId == tabModel.getActiveTabId()) {
                    desktopPip.conceal();
                    return;
                }
                if (view == disconnectedHome) disconnectedHome = null;
                if (view == firstPaintView && !PortalNativeBackdrop.isExactHomeGet(
                        firstPaintGetUrl, url, prefs.getPortalOrigin())) clearFirstPaintWatch(view);
                clearNativeWallpaper(view, false);
                applyOpaqueWebBackdrop(view, url);
                tabCommitted.put(tabId, false);
                clearHostedDockGlass(view);
                if (dockCropView == view) dockCropView = null;
                if (view instanceof PortalSwipeWebView) ((PortalSwipeWebView) view).invalidateSwipeEditor();
                if (tabId == tabModel.getActiveTabId()) closeMediaPreview();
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
                clearFirstPaintWatch(view);
                tabCommitted.put(tabId, true);
                applyWebSafeAreaInsets(view);
                syncTabNavigationState(tabId, view, url);
                scheduleBackdropCapture(40);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                clearFirstPaintWatch(view);
                tabCommitted.put(tabId, true);
                TabModel.Tab t = tabModel.findById(tabId);
                if (t != null) t.isLoading = false;
                applyWebSafeAreaInsets(view);
                syncTabNavigationState(tabId, view, url);
                readHostedDockGlass(view);
                uiHandler.postDelayed(() -> readHostedDockGlass(view, true), 350);
                scheduleBackdropCapture(50);
            }

            @Override
            public void doUpdateVisitedHistory(WebView view, String url, boolean isReload) {
                // Same-document navigation may not invoke onPageStarted.
                if (!isReload && tabId == tabModel.getActiveTabId()) {
                    updateNativeWallpaper();
                    updateDesktopDock();
                }
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request == null || !request.isForMainFrame()) return;
                String failed = request.getUrl() != null ? request.getUrl().toString() : "";
                if (view == disconnectedHome) disconnectedHome = null;
                if (view == firstPaintView && tabId == firstPaintTabId && error != null
                        && tabId == tabModel.getActiveTabId() && failed.equals(firstPaintGetUrl)
                        && LauncherPanelNavigation.canReconnectHome(request.getMethod(), failed,
                                prefs.getPortalHomeUrl(), prefs.getPortalOrigin(), error.getErrorCode())) {
                    disconnectedHome = view;
                }
                clearFirstPaintWatch(view);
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
                if (pinningDesktop() && tabId == tabModel.getActiveTabId()) desktopPip.conceal();
                clearNativeWallpaper(view, false);
                clearFirstPaintWatch(view);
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

    private void applyWebSafeAreaInsetsToAll() {
        for (int i = 0; i < webViews.size(); i++) {
            WebView wv = webViews.valueAt(i);
            if (wv != null) {
                applyWebSafeAreaInsets(wv);
            }
        }
    }

    /**
     * Inject idempotent pure-CSS safe-area variables so Portal headers clear the status bar /
     * display cutout and scroll content clears the floating 56dp bottom dock while preserving
     * 100% edge-to-edge full-bleed backgrounds behind system bars.
     */
    private String desktopGridScript() {
        if (desktopGrid != null) return desktopGrid;
        try (java.io.InputStream in = getAssets().open("desktop-grid.js");
             java.io.ByteArrayOutputStream bytes = new java.io.ByteArrayOutputStream()) {
            byte[] chunk = new byte[4096];
            for (int n; (n = in.read(chunk)) != -1;) bytes.write(chunk, 0, n);
            desktopGrid = bytes.toString("UTF-8");
        } catch (java.io.IOException missing) {
            desktopGrid = ""; // The hosted desktop can still negotiate its own viewport.
        }
        return desktopGrid;
    }

    private void applyWebSafeAreaInsets(WebView wv) {
        if (wv == null || tokens == null) return;
        float d = tokens.density > 0f ? tokens.density : 1f;
        int topCss = (int) Math.ceil(insetTop / d);
        int leftCss = (int) Math.ceil(insetLeft / d);
        int rightCss = (int) Math.ceil(insetRight / d);
        // The container already loses the IME's height. Do not reserve it twice.
        int dockClearCss = imeVisible
                ? 0
                : (int) Math.ceil((insetBottom + (desktopOwnsDock ? 0f
                        : tokens.dockHeightPx + tokens.edgeMarginPx * 2f)) / d);
        String css = buildSafeAreaCss(topCss, rightCss, leftCss, dockClearCss);
        PortalUriPolicy.Origin origin = prefs.getPortalOrigin();
        boolean desktop = desktopOwnsDock && isDesktopStream(wv.getUrl(), origin);
        // The document can navigate between the Java callback and JS execution.
        // Restrict the fallback to the top-level trusted interactive desktop.
        String grid = desktop
                ? "if(window.top===window&&location.origin===" + quoteJsString(origin.display())
                    + "&&location.pathname==='/portal/desktop'&&document.querySelector('#view>#stream')"
                    + "&&!document.body.hasAttribute('data-embed')){"
                    + "document.documentElement.setAttribute('data-mios-native-desktop','true');"
                    + "(function(){" + desktopGridScript() + "})();}"
                : "document.documentElement.removeAttribute('data-mios-native-desktop');";
        String js = "(function(){"
                + nativeDockPresentationScript(prefs.getPortalOrigin())
                + "var css=" + quoteJsString(css) + ";"
                + "var s=document.getElementById('mios-native-safe-area');"
                + "if(!s){s=document.createElement('style');s.id='mios-native-safe-area';"
                + "(document.head||document.documentElement).appendChild(s);}"
                + "if(s.textContent!==css){s.textContent=css;}"
                + grid + "})();";
        try {
            wv.evaluateJavascript(js, null);
        } catch (RuntimeException ignored) {
            // View may be tearing down.
        }
    }

    static String nativeDockPresentationScript(PortalUriPolicy.Origin origin) {
        if (origin == null || !"https".equals(origin.scheme)) return "";
        // This marker only selects Web layout. It grants neither WebView access nor hardware permissions.
        // Compare inside the executing document too: a committed WebView can redirect before evaluation.
        return "if(window.top===window&&document.documentElement"
                + "&&window.location.origin===" + quoteJsString(origin.display()) + "){"
                + "document.documentElement.setAttribute('data-mios-native-dock','true');}";
    }

    static String buildSafeAreaCss(int topCss, int rightCss, int leftCss, int dockClearCss) {
        int safeTop = Math.max(0, topCss);
        int safeRight = Math.max(0, rightCss);
        int safeLeft = Math.max(0, leftCss);
        int safeBottom = Math.max(0, dockClearCss);
        return ":root{"
                + "--mh-safe-top:max(env(safe-area-inset-top,0px)," + safeTop + "px) !important;"
                + "--mh-safe-right:max(env(safe-area-inset-right,0px)," + safeRight + "px) !important;"
                + "--mh-safe-left:max(env(safe-area-inset-left,0px)," + safeLeft + "px) !important;"
                + "--mh-safe-bottom:max(env(safe-area-inset-bottom,0px)," + safeBottom + "px) !important;"
                + "scroll-padding-top:" + (safeTop + 8) + "px;"
                + "scroll-padding-bottom:" + (safeBottom + 8) + "px;"
                + "}"
                + ".mh-top{margin-top:calc(var(--mh-shell-gap,8px) + " + safeTop + "px) !important;"
                + "padding-top:0px !important;min-height:var(--mh-top-height,48px) !important;}"
                + "html[data-mios-native-dock=true]:has(#view>#stream){"
                + "--mios-safe-top:var(--mh-safe-top);--mios-safe-right:var(--mh-safe-right);"
                + "--mios-safe-left:var(--mh-safe-left);--mios-safe-bottom:var(--mh-safe-bottom);}"
                // Match the hosted viewer even during a rolling server update.
                + "html[data-mios-native-dock=true] body:not([data-embed]) #view:has(>#stream){"
                + "top:var(--mios-safe-top);right:var(--mios-safe-right);left:var(--mios-safe-left);"
                + "bottom:var(--mios-safe-bottom);width:auto;height:auto;}"
                + "html[data-mios-native-dock=true] body.osk-docked:not([data-embed]) #view:has(>#stream){"
                + "bottom:max(var(--mios-safe-bottom),var(--mios-osk-h,0px));}"
                // Reserve physical safe-area offsets for the controls. The
                // picture itself extends through the system status/cutout area.
                + "html[data-mios-native-desktop] body:not([data-embed]) #view:has(>#stream){"
                + "inset:0!important;width:auto!important;height:auto!important;}"
                + "html[data-mios-native-desktop] body.osk-docked:not([data-embed]) #view:has(>#stream){"
                + "bottom:var(--mios-osk-h,0px)!important;}"
                + "html[data-mios-native-dock=true]:not(:has(.mh-shell,#view>#stream)) body{"
                + "padding-top:max(env(safe-area-inset-top,0px)," + safeTop + "px);"
                + "padding-right:max(env(safe-area-inset-right,0px)," + safeRight + "px);"
                + "padding-left:max(env(safe-area-inset-left,0px)," + safeLeft + "px);"
                + "padding-bottom:" + safeBottom + "px;}";
    }

    private static String quoteJsString(String s) {
        return "'" + s.replace("\\", "\\\\").replace("'", "\\'").replace("\n", "\\n") + "'";
    }

    private void syncTabNavigationState(int tabId, WebView view, String url) {
        TabModel.Tab t = tabModel.findById(tabId);
        if (t == null) return;
        t.canGoBack = view.canGoBack();
        t.canGoForward = view.canGoForward();
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, prefs.getPortalOrigin());
        if (ev.isAllowed()) {
            tabModel.updateCommitted(tabId, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
            prefs.recordHistory(ev.normalizedUrl);
        }
        if (tabId == tabModel.getActiveTabId()) {
            refreshChrome();
        }
    }

    private void navigateTab(int tabId, String rawInput, boolean userTyped) {
        closeMediaPreview();
        TabModel.Tab tab = tabModel.findById(tabId);
        if (tab == null) return;
        pendingInitialUrl = null;
        pendingRestoreWebState = null;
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
        boolean firstPaint = !tabCommitted.get(tabId);
        tabCommitted.put(tabId, false);
        tabModel.clearError(tabId);
        tabModel.updateCommitted(tabId, ev.normalizedUrl, ev.origin.display(), ev.isPortal(), ev.lookalikeWarning);
        prefs.recordHistory(ev.normalizedUrl);
        WebView wv = ensureWebView(tab);
        showActiveTab();
        clearNativeWallpaper(wv, false);
        applyOpaqueWebBackdrop(wv, ev.normalizedUrl);
        clearFirstPaintWatch(wv);
        if (firstPaint) watchFirstPaint(wv, tabId, ev.normalizedUrl);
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

    // The desktop supplies its own navigation handle, HUD and dock. Keep the
    // browser controls on the picker, authentication and all other origins.
    static boolean isDesktopStream(String url, PortalUriPolicy.Origin origin) {
        if (origin == null || !"https".equals(origin.scheme) || url == null) return false;
        PortalUriPolicy.Evaluation check = PortalUriPolicy.evaluate(url, origin);
        if (!check.isPortal()) return false;
        try {
            java.net.URI uri = new java.net.URI(check.normalizedUrl);
            if (!"/portal/desktop".equals(uri.getRawPath())) return false;
            String query = uri.getRawQuery();
            if (query == null) return false;
            boolean stream = false;
            for (String pair : query.split("&")) {
                if ("embed=1".equals(pair)) return false;
                if ((pair.startsWith("c=") && pair.length() > 2) || "own=1".equals(pair)) stream = true;
            }
            return stream;
        } catch (java.net.URISyntaxException e) {
            return false;
        }
    }

    private void updateDesktopDock() {
        if (bottomDockWrap == null || tabModel == null || prefs == null) return;
        TabModel.Tab active = tabModel.getActiveTab();
        WebView view = active == null ? null : webViews.get(active.id);
        boolean owns = view != null && tabCommitted.get(active.id)
                && active.errorKind == TabModel.ErrorKind.NONE
                && (mediaPreview == null || !mediaPreview.isOpen())
                && isDesktopStream(view.getUrl(), prefs.getPortalOrigin());
        boolean changed = desktopOwnsDock != owns;
        desktopOwnsDock = owns;
        bottomDockWrap.setVisibility(imeVisible || owns ? View.GONE : View.VISIBLE);
        if (desktopPip != null) {
            desktopPip.select(owns && !imeVisible ? view : null, prefs.getPortalOrigin());
        }
        if (changed && view != null) applyWebSafeAreaInsets(view);
    }

    private void showActiveTab() {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null) return;
        updateLoadingPlaceholderVisibility(active);
        updateDesktopDock();
        for (int i = 0; i < webViews.size(); i++) {
            int id = webViews.keyAt(i);
            WebView wv = webViews.valueAt(i);
            wv.setVisibility(id == active.id && active.errorKind == TabModel.ErrorKind.NONE
                    ? View.VISIBLE : View.GONE);
        }
        updateNativeWallpaper();
    }

    private void updateDockProgress() {
        TabModel.Tab active = tabModel.getActiveTab();
        progressBar.setVisibility(active != null && active.isLoading && !mediaPreview.isOpen()
                ? View.VISIBLE : View.GONE);
    }

    private void refreshChrome() {
        TabModel.Tab active = tabModel.getActiveTab();
        if (active == null) return;

        showActiveTab();
        String originDisplay = !active.committedOrigin.isEmpty() ? active.committedOrigin : active.url;
        String compactHost = originDisplay.replaceFirst("^https://", "");
        if (active.isPortal && !active.title.isEmpty() && !active.title.equals(getString(R.string.new_tab_title))) {
            omniboxLabel.setText(active.title);
        } else {
            omniboxLabel.setText(compactHost);
        }
        if (omniboxOverlay.getVisibility() != View.VISIBLE) {
            addressField.setText(active.url);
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

        reloadStopBtn.setImageDrawable(applicationGlyph(
                active.isLoading ? R.drawable.portal_glyph_stop : R.drawable.portal_glyph_reload));
        setActionDescription(reloadStopBtn, getString(active.isLoading ? R.string.action_stop : R.string.action_reload));

        updateDockProgress();
        reloadStopBtn.setVisibility(active.isLoading || active.errorKind != TabModel.ErrorKind.NONE
                ? View.VISIBLE : View.GONE);
        toolsReloadBtn.setText(active.isLoading ? R.string.action_stop : R.string.action_reload);
        progressBar.setProgress(Math.max(0, Math.min(100, active.progress)));

        WebView wv = webViews.get(active.id);
        applyHostedDockInk();
        if (wv != null && hostedGlassView != wv && !active.isLoading) readHostedDockGlass(wv);
        boolean returnToTerminal = this instanceof TerminalPortalActivity && (wv == null || !wv.canGoBack());
        boolean canBack = returnToTerminal || (wv != null && wv.canGoBack());
        backBtn.setContentDescription(getString(returnToTerminal ? R.string.return_to_terminal : R.string.action_back));
        boolean canFwd = wv != null && wv.canGoForward();
        backBtn.setEnabled(canBack);
        backBtn.setVisibility(canBack ? View.VISIBLE : View.GONE);
        forwardBtn.setEnabled(canFwd);
        toolsForwardBtn.setVisibility(canFwd ? View.VISIBLE : View.GONE);
        int tabCount = tabModel.count();
        tabsBtn.setImageDrawable(BrowserChromeIcons.tabCount(applicationGlyph(R.drawable.portal_glyph_tabs),
                tabCount, tokens.textPrimary));
        setActionDescription(tabsBtn, getResources().getQuantityString(R.plurals.action_tabs_count, tabCount, tabCount));

        if (active.errorKind != TabModel.ErrorKind.NONE) {
            errorOverlay.setVisibility(View.VISIBLE);
            boolean isTls = active.errorKind == TabModel.ErrorKind.TLS;
            errorIcon.setImageDrawable(BrowserChromeIcons.of(
                    isTls ? BrowserChromeIcons.Kind.WARNING : BrowserChromeIcons.Kind.ERROR,
                    isTls ? tokens.warn : tokens.error));
            errorTitle.setText(active.errorTitle);
            boolean meshOffline = active.errorKind == TabModel.ErrorKind.OFFLINE
                    && !BuildConfig.MIOS_APP_ONLY && !BuildConfig.MIOS_TV_BROWSER
                    && PortalUriPolicy.evaluate(active.url, prefs.getPortalOrigin()).isPortal()
                    && PortalUriPolicy.evaluate(getString(R.string.mesh_portal_url),
                            prefs.getPortalOrigin()).isPortal();
            errorDetail.setText(meshOffline ? getString(R.string.vpn_offline_hint) : active.errorDetail);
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

    private boolean anyPaneVisible() {
        return (omniboxOverlay != null && omniboxOverlay.getVisibility() == View.VISIBLE)
                || (tabSwitcherOverlay != null && tabSwitcherOverlay.getVisibility() == View.VISIBLE)
                || (toolsOverlay != null && toolsOverlay.getVisibility() == View.VISIBLE)
                || (settingsOverlay != null && settingsOverlay.getVisibility() == View.VISIBLE);
    }

    private void hideAllPanes(FrameLayout except) {
        if (omniboxOverlay != except && omniboxOverlay != null) {
            omniboxOverlay.setVisibility(View.GONE);
            hideKeyboard(addressField);
        }
        if (tabSwitcherOverlay != except && tabSwitcherOverlay != null) {
            tabSwitcherOverlay.setVisibility(View.GONE);
        }
        if (toolsOverlay != except && toolsOverlay != null) {
            toolsOverlay.setVisibility(View.GONE);
        }
        if (settingsOverlay != except && settingsOverlay != null) {
            settingsOverlay.setVisibility(View.GONE);
            hideKeyboard(settingsUrlInput);
        }
    }

    private void showPaneAnimated(FrameLayout overlay, View card) {
        overlay.setVisibility(View.VISIBLE);
        boolean animate = tokens.panelTransitionMs > 0
                && (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || ValueAnimator.areAnimatorsEnabled());
        if (animate) {
            card.animate().cancel();
            card.setAlpha(0f);
            card.setTranslationY(tokens.shadowYPx);
            card.animate()
                    .alpha(1f)
                    .translationY(0f)
                    .setDuration(tokens.panelTransitionMs)
                    .setInterpolator(new DecelerateInterpolator())
                    .start();
        } else {
            card.setAlpha(1f);
            card.setTranslationY(0f);
        }
        applyWindowBlur(true);
    }

    private void hidePane(FrameLayout overlay, View card) {
        card.animate().cancel();
        overlay.setVisibility(View.GONE);
        applyWindowBlur(anyPaneVisible());
    }

    private void showOmnibox() {
        hideAllPanes(omniboxOverlay);
        captureBackdropNow();
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) {
            addressField.setText(active.url);
            addressField.selectAll();
        }
        showPaneAnimated(omniboxOverlay, omniboxCard);
        addressField.requestFocus();
        showKeyboard(addressField);
    }

    private void hideOmnibox() {
        hideKeyboard(addressField);
        addressField.clearFocus();
        hidePane(omniboxOverlay, omniboxCard);
        refreshChrome();
    }

    private void submitAddress() {
        String raw = addressField.getText() == null ? "" : addressField.getText().toString();
        hideOmnibox();
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) {
            navigateTab(active.id, raw, true);
        }
    }

    private void showTabSwitcher() {
        closeMediaPreview();
        ensureActiveTabWebViewReady();
        hideAllPanes(tabSwitcherOverlay);
        captureBackdropNow();
        rebuildTabSwitcherList();
        showPaneAnimated(tabSwitcherOverlay, tabSwitcherCard);
    }

    private void hideTabSwitcher() {
        hidePane(tabSwitcherOverlay, tabSwitcherCard);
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
            row.setPadding(Math.round(tokens.edgeMarginPx + tokens.insetPx), Math.round(tokens.insetPx * 2),
                    Math.round(tokens.edgeMarginPx), Math.round(tokens.insetPx * 2));
            row.setBackground(new MiOSGlassLayerDrawable(
                    row, root, tokens,
                    isActive ? MiOSGlassDrawable.Variant.ACTIVE_TAB : MiOSGlassDrawable.Variant.STANDARD,
                    tokens.cornerRadiusSmPx, this));
            LinearLayout.LayoutParams rlp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            rlp.topMargin = Math.round(tokens.edgeMarginPx);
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
                    clearNativeWallpaper(victim, false);
                    clearFirstPaintWatch(victim);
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
            close.setImageDrawable(applicationGlyph(R.drawable.portal_glyph_close));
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

    private void updateAgentGlowState() {
        if (toolsGlowDrawable != null) {
            boolean active = aiModeActive || (toolsOverlay != null && toolsOverlay.getVisibility() == View.VISIBLE);
            toolsGlowDrawable.setActive(active);
        }
    }

    static boolean supportsTerminalPair(int sdk, boolean tv, boolean appOnly) {
        // Android 12L added adjacent launches from full-screen activities.
        return sdk >= Build.VERSION_CODES.S_V2 && !tv && !appOnly;
    }

    private Intent terminalPairIntent() {
        if (this instanceof TerminalPortalActivity) return null;
        if (!supportsTerminalPair(Build.VERSION.SDK_INT, BuildConfig.MIOS_TV_BROWSER,
                BuildConfig.MIOS_APP_ONLY)) return null;
        Intent launch = getPackageManager().getLaunchIntentForPackage(LauncherModel.TERMINAL_PACKAGE);
        if (launch == null || launch.getComponent() == null
                || !LauncherModel.TERMINAL_PACKAGE.equals(launch.getComponent().getPackageName())) {
            return null;
        }
        // Leave the current tab intact. Reuse Terminal's existing task and let Android
        // decide placement. Never send the page URL, cookies or input to the guest.
        return launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_LAUNCH_ADJACENT);
    }

    private void openTerminalBesidePortal() {
        Intent launch = terminalPairIntent();
        if (launch == null) {
            toolsTerminalBtn.setVisibility(View.GONE);
            Toast.makeText(this, R.string.launcher_app_missing, Toast.LENGTH_SHORT).show();
            return;
        }
        try {
            hideTools();
            startActivity(launch);
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    // Only Android Settings can confirm another app's Always-on state. Avoid storing a
    // local "configured" bit or treating an arbitrary VPN as proof of Portal access.
    private void showVpnSetup() {
        if (BuildConfig.MIOS_APP_ONLY || BuildConfig.MIOS_TV_BROWSER) return;
        new AlertDialog.Builder(this)
                .setTitle(R.string.tools_tailscale_boot)
                .setMessage(R.string.vpn_setup_steps)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(R.string.vpn_open_settings, (dialog, which) -> {
                    try {
                        startActivity(new Intent(Settings.ACTION_VPN_SETTINGS));
                    } catch (ActivityNotFoundException | SecurityException e) {
                        Toast.makeText(this, R.string.vpn_manual_settings, Toast.LENGTH_LONG).show();
                    }
                }).show();
    }

    private void showTools() {
        toolsTerminalBtn.setVisibility(terminalPairIntent() != null ? View.VISIBLE : View.GONE);
        closeMediaPreview();
        hideAllPanes(toolsOverlay);
        captureBackdropNow();
        rebuildToolsPane();
        showPaneAnimated(toolsOverlay, toolsCard);
        updateAgentGlowState();
        updateLivingPulseSchedule();
    }

    private void hideTools() {
        hidePane(toolsOverlay, toolsCard);
        updateAgentGlowState();
        updateLivingPulseSchedule();
    }

    private void rebuildToolsPane() {
        TabModel.Tab active = tabModel.getActiveTab();
        boolean bookmarked = active != null && prefs.isBookmarked(active.url);
        toolsBookmarkToggleBtn.setText(bookmarked ? R.string.tools_bookmark_remove : R.string.tools_bookmark_add);
        toolsBookmarkToggleBtn.setEnabled(active != null && !active.url.isEmpty());

        toolsBookmarksContainer.removeAllViews();
        List<String> bookmarks = prefs.getBookmarks();
        if (bookmarks.isEmpty()) {
            TextView empty = new TextView(this);
            empty.setText(R.string.tools_bookmarks_empty);
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            empty.setTextColor(tokens.textSecondary);
            int pad = Math.round(tokens.panelPinnedGapPx * 2);
            empty.setPadding(pad, pad, pad, pad);
            toolsBookmarksContainer.addView(empty);
        } else {
            for (String url : bookmarks) {
                toolsBookmarksContainer.addView(makeToolLinkRow(url.replaceFirst("^https://", ""), url, v -> {
                    hideTools();
                    TabModel.Tab t = tabModel.getActiveTab();
                    if (t != null) navigateTab(t.id, url, false);
                }));
            }
        }

        toolsHistoryContainer.removeAllViews();
        WebView activeWv = active != null ? webViews.get(active.id) : null;
        WebBackForwardList bfList = activeWv != null ? activeWv.copyBackForwardList() : null;
        java.util.List<String> shownUrls = new java.util.ArrayList<>();
        if (bfList != null && bfList.getSize() > 0) {
            int currentIdx = bfList.getCurrentIndex();
            int start = bfList.getSize() - 1;
            int min = Math.max(0, bfList.getSize() - 8);
            for (int i = start; i >= min; i--) {
                WebHistoryItem item = bfList.getItemAtIndex(i);
                if (item == null || item.getUrl() == null) continue;
                String safeHistUrl = PortalUriPolicy.redactSensitiveParams(item.getUrl());
                shownUrls.add(safeHistUrl);
                String title = item.getTitle() != null && !item.getTitle().isEmpty()
                        ? item.getTitle() : safeHistUrl;
                final int steps = i - currentIdx;
                toolsHistoryContainer.addView(makeToolLinkRow(title, safeHistUrl, v -> {
                    hideTools();
                    if (steps != 0 && activeWv.canGoBackOrForward(steps)) {
                        activeWv.goBackOrForward(steps);
                        refreshChrome();
                    }
                }));
            }
        }
        for (String histUrl : prefs.getHistory()) {
            if (shownUrls.contains(histUrl)) continue;
            shownUrls.add(histUrl);
            toolsHistoryContainer.addView(makeToolLinkRow(histUrl.replaceFirst("^https://", ""), histUrl, v -> {
                hideTools();
                TabModel.Tab t = tabModel.getActiveTab();
                if (t != null) navigateTab(t.id, histUrl, false);
            }));
            if (shownUrls.size() >= 10) break;
        }
        if (shownUrls.isEmpty()) {
            TextView empty = new TextView(this);
            empty.setText(R.string.tools_history_empty);
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            empty.setTextColor(tokens.textSecondary);
            int pad = Math.round(tokens.panelPinnedGapPx * 2);
            empty.setPadding(pad, pad, pad, pad);
            toolsHistoryContainer.addView(empty);
        }
    }

    private View makeToolLinkRow(String titleText, String subText, View.OnClickListener listener) {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.VERTICAL);
        int padH = Math.round(tokens.insetPx * 2);
        int padV = Math.round(tokens.edgeMarginPx + tokens.focusWidthPx);
        row.setPadding(padH, padV, padH, padV);
        row.setMinimumHeight(tokens.touchTargetPx);
        row.setBackground(new MiOSGlassLayerDrawable(
                row, root, tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusSmPx, this));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        lp.topMargin = Math.round(tokens.insetPx);
        row.setLayoutParams(lp);

        TextView title = new TextView(this);
        title.setText(titleText);
        title.setSingleLine(true);
        title.setEllipsize(TextUtils.TruncateAt.END);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        title.setTextColor(tokens.textPrimary);

        TextView sub = new TextView(this);
        sub.setText(subText);
        sub.setSingleLine(true);
        sub.setEllipsize(TextUtils.TruncateAt.MIDDLE);
        sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
        sub.setTextColor(tokens.textSecondary);

        row.addView(title);
        row.addView(sub);
        row.setOnClickListener(listener);
        return row;
    }

    private void showSettings() {
        hideAllPanes(settingsOverlay);
        captureBackdropNow();
        settingsUrlInput.setText(prefs.getPortalHomeUrl());
        settingsError.setVisibility(View.GONE);
        reducedTransparencySwitch.setChecked(prefs.isReducedTransparency());
        updateThemeButtons();
        showPaneAnimated(settingsOverlay, settingsCard);
    }

    private void hideSettings() {
        hideKeyboard(settingsUrlInput);
        hidePane(settingsOverlay, settingsCard);
    }

    private void applyMeshPortalPreset(boolean navigateNow) {
        String meshUrl = getString(R.string.mesh_portal_url);
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(meshUrl, null);
        if (!ev.isAllowed()) return;
        prefs.setPortalHomeUrl(ev.normalizedUrl);
        if (settingsUrlInput != null) {
            settingsUrlInput.setText(ev.normalizedUrl);
        }
        if (settingsError != null) {
            settingsError.setVisibility(View.GONE);
        }
        hideSettings();
        PortalUriPolicy.Origin portalOrigin = prefs.getPortalOrigin();
        for (TabModel.Tab t : tabModel.getTabs()) {
            PortalUriPolicy.Evaluation rev = PortalUriPolicy.evaluate(t.url, portalOrigin);
            if (rev.isAllowed()) {
                tabModel.updateCommitted(t.id, rev.normalizedUrl, rev.origin.display(), rev.isPortal(), rev.lookalikeWarning);
            }
        }
        if (navigateNow) {
            TabModel.Tab active = tabModel.getActiveTab();
            if (active != null) {
                navigateTab(active.id, ev.normalizedUrl, false);
                return;
            }
        }
        refreshChrome();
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

    private void applyReducedTransparency(boolean reduced) {
        prefs.setReducedTransparency(reduced);
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), reduced);
        applyThemeAndGlass();
        refreshChrome();
        if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            rebuildTabSwitcherList();
        }
        if (toolsOverlay.getVisibility() == View.VISIBLE) {
            rebuildToolsPane();
        }
        updateLivingPulseSchedule();
        scheduleBackdropCapture(0);
    }

    private void selectThemeMode(PortalPreferences.ThemeMode mode) {
        prefs.setThemeMode(mode);
        tokens = MiOSThemeTokens.resolve(this, mode, prefs.isReducedTransparency());
        applyThemeAndGlass();
        refreshChrome();
        if (tabSwitcherOverlay.getVisibility() == View.VISIBLE) {
            rebuildTabSwitcherList();
        }
        if (toolsOverlay.getVisibility() == View.VISIBLE) {
            rebuildToolsPane();
        }
        updateLivingPulseSchedule();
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
                    ? Math.max(16, Math.round(tokens.shadowBlurPx)) : 0);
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

    private Drawable applicationGlyph(int resource) {
        Drawable icon = getDrawable(resource).mutate();
        icon.setTint(tokens.textPrimary);
        return icon;
    }

    private static void setActionDescription(ImageButton button, String description) {
        if (description.equals(button.getContentDescription())) return;
        button.setContentDescription(description);
        if (Build.VERSION.SDK_INT >= 26) button.setTooltipText(description);
    }

    private void styleTvFocus(View control) {
        if (BuildConfig.MIOS_TV_BROWSER) control.setForeground(getDrawable(R.drawable.mios_tv_focus));
    }

    private ImageButton makeIconButton(String description, View.OnClickListener listener) {
        ImageButton btn = new ImageButton(this);
        setActionDescription(btn, description);
        btn.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        btn.setOnClickListener(listener);
        btn.setFocusable(true);
        styleTvFocus(btn);
        return btn;
    }

    private TextView makePillButton(String label, View.OnClickListener listener) {
        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setSingleLine(true);
        tv.setClickable(true);
        tv.setFocusable(true);
        tv.setOnClickListener(listener);
        styleTvFocus(tv);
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

    TabModel getTabModelForTest() {
        ensureActiveTabWebViewReady();
        return tabModel;
    }
    MiOSThemeTokens getTokensForTest() { return tokens; }
    boolean isOmniboxVisibleForTest() { return omniboxOverlay.getVisibility() == View.VISIBLE; }
    boolean isTabSwitcherVisibleForTest() { return tabSwitcherOverlay.getVisibility() == View.VISIBLE; }
    boolean isToolsVisibleForTest() { return toolsOverlay.getVisibility() == View.VISIBLE; }
    boolean isSettingsVisibleForTest() { return settingsOverlay.getVisibility() == View.VISIBLE; }
    String getAddressTextForTest() { return addressField.getText() == null ? "" : addressField.getText().toString(); }
    String getOmniboxLabelTextForTest() { return omniboxLabel.getText() == null ? "" : omniboxLabel.getText().toString(); }
    void openOmniboxForTest() { showOmnibox(); }
    void openTabSwitcherForTest() {
        ensureActiveTabWebViewReady();
        showTabSwitcher();
    }
    void openToolsForTest() { showTools(); }
    void openSettingsForTest() { showSettings(); }
    void navigateForTest(String input) {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluateUserInput(input, prefs.getPortalOrigin());
        if (ev.isAllowed()) {
            ensureActiveTabWebViewReady();
        }
        TabModel.Tab active = tabModel.getActiveTab();
        if (active != null) navigateTab(active.id, input, true);
    }
    void setThemeModeForTest(PortalPreferences.ThemeMode mode) { selectThemeMode(mode); }
    void setReducedTransparencyForTest(boolean reduced) { applyReducedTransparency(reduced); }
    void captureBackdropForTest() { captureBackdropNow(); }
    boolean hasTopBarForTest() { return false; }
    ViewGroup getChromeOverlayForTest() { return chromeOverlay; }
    View getWebContainerForTest() { return webContainer; }
    View getRootViewForTest() { return root; }
    View getBottomDockForTest() { return bottomDock; }
    ViewGroup getDockRowForTest() { return dockRow; }
    ViewGroup getMediaDockRowForTest() { return mediaDockRow; }
    void openMediaForTest() { mediaPreview.show(); }
    void closeMediaForTest() { mediaPreview.close(); }
    View getOmniboxPillForTest() { return omniboxPill; }
    View getOmniboxCardForTest() { return omniboxCard; }
    View getToolsCardForTest() { return toolsCard; }
    View getSettingsCardForTest() { return settingsCard; }
    View getTabSwitcherOverlayForTest() { return tabSwitcherOverlay; }
    MiOSBackdropView getBackdropViewForTest() { return backdropView; }
    boolean isErrorVisibleForTest() { return errorOverlay.getVisibility() == View.VISIBLE; }
}
