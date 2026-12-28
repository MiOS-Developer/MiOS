package io.mios.portal;

import android.animation.ValueAnimator;
import android.app.Activity;
import android.app.WallpaperManager;
import android.app.role.RoleManager;
import android.content.ActivityNotFoundException;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ApplicationInfo;
import android.content.pm.LauncherActivityInfo;
import android.content.pm.LauncherApps;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.os.UserHandle;
import android.provider.Settings;
import android.text.Editable;
import android.text.InputType;
import android.text.TextUtils;
import android.text.TextWatcher;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Date;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/**
 * Native MiOS Glass Android Homescreen / Launcher (v1.3).
 *
 * - ZERO WebView instantiation for instant cold start even under heavy VM CPU load.
 * - Desktop-derived status island with Android providers and a camera-safe center gap.
 * - Ping-pong double-buffered aurora backdrop ({@code Bitmap[2]} + {@code prepareToDraw()});
 *   no continuous full-tree invalidation loop.
 * - Conditional 1-tap "Set MiOS as Default Home Screen" banner (auto-hides once default).
 * - Symmetrically distributed single 56dp ({@code mios_dock_height}) floating crystal dock.
 * - Long-press Glass App Action Sheet with Pin/Unpin Home, Pin/Unpin Dock, App Info, and
 *   Uninstall for non-system apps.
 */
public class HomeLauncherActivity extends Activity implements MiOSGlassLayerDrawable.BackdropProvider {

    private static final int REQ_ROLE_HOME = 409;
    private static final float BACKDROP_SCALE = 0.25f;

    private PortalPreferences prefs;
    private MiOSThemeTokens tokens;
    private LauncherIcons icons;
    private LauncherApps launcherApps;
    private ConnectivityManager connectivityManager;
    private final Handler uiHandler = new Handler(Looper.getMainLooper());

    private final List<LauncherAppEntry> catalog = new ArrayList<>();
    private final List<String> homePinnedKeys = new ArrayList<>();
    private boolean desktopDock = true;
    private final List<String> dockPinnedKeys = new ArrayList<>();
    private LauncherModel.FilterMode drawerFilter = LauncherModel.FilterMode.ALL;
    private LauncherAppEntry selectedActionEntry;

    private boolean resumed = false;
    private boolean dateReceiverRegistered = false;
    private boolean networkRegistered = false;
    private boolean launcherCallbackRegistered = false;
    private boolean imeVisible = false;
    private boolean vpnActive = false;
    private boolean wifiConnected = false;
    private boolean cellConnected = false;
    private int insetTop = 0;
    private int insetBottom = 0;
    private int insetLeft = 0;
    private int insetRight = 0;
    private float glowAngleDeg = 0f;
    private boolean captureScheduled = false;
    private float swipeStartY = 0f;
    private float swipeStartX = 0f;
    private boolean swipeTracking = false;
    private LauncherPortalPanel portalPanel;
    private float portalSwipeX, portalSwipeY;
    private long portalSwipeStartedAt;
    private boolean portalSwipeArmed, portalSwipeClosing;

    private final Bitmap[] backdropBuffers = new Bitmap[2];
    /** GPU-only HARDWARE snapshot of the living wallpaper for the glass (never recycled while shaders hold it). */
    private volatile Bitmap liveBackdropBmp;
    /** Living-wallpaper glass refresh interval: the glass refracts the moving wallpaper at this rate. */
    private static final long LIVE_GLASS_INTERVAL_MS = 90L;
    private final Runnable liveGlassRunnable = new Runnable() {
        @Override
        public void run() {
            if (!canAnimateLauncherWallpaper() || !backdropView.isLive()) return;
            captureBackdropNow();
            uiHandler.postDelayed(this, LIVE_GLASS_INTERVAL_MS);
        }
    };
    private final Canvas[] backdropCanvases = new Canvas[2];
    private volatile int activeBackdropIndex = 0;
    private OnBackInvokedCallback backCallback;
    private BrowserChromeIcons.AgentGlowRingDrawable drawerGlowDrawable;

    // Root & Backdrop
    private FrameLayout root;
    private FrameLayout backdropLayer;
    private MiOSBackdropView backdropView;

    // Main Home Column (Single Header Pill + Scroll Workspace + Symmetric 56dp Dock)
    private LinearLayout mainColumn;
    private FrameLayout headerPillWrap;
    private TextView headerClockText;
    private TextView headerBatteryText;
    private LinearLayout headerLeftGroup;
    private LinearLayout headerRightGroup;
    private View headerCutoutSpacer;
    private int cutoutWidthPx = 0;
    private int cutoutBottomPx = 0;
    private int batteryPct = -1;
    private boolean batteryCharging = false;
    private LinearLayout headerPill;
    private TextView headerTitleText;
    private ImageView headerNetIcon;
    private ImageButton headerNotifications, headerSettings, headerPower;

    private ScrollView homeScroll;
    private LinearLayout homeContent;
    private LinearLayout defaultHomeBanner;
    private ImageView defaultHomeBannerIcon;
    private TextView defaultHomeBannerText;
    private ImageView defaultHomeBannerChevron;

    private LinearLayout searchPill;
    private ImageView searchIcon;
    private EditText homeSearchInput;
    private ImageButton homeSearchClearBtn;
    private LinearLayout searchResultsCard;

    private LinearLayout heroRow;
    private LinearLayout heroPortalCard;
    private ImageView heroPortalIcon;
    private TextView heroPortalTitle;
    private TextView heroPortalBadge;
    private LinearLayout heroVmCard;
    private ImageView heroVmIcon;
    private TextView heroVmTitle;
    private TextView heroVmBadge;
    private LinearLayout heroTailscaleCard;
    private ImageView heroTailscaleIcon;
    private TextView heroTailscaleTitle;
    private TextView heroTailscaleBadge;

    private LinearLayout favoritesHeaderRow;
    private TextView favoritesHeading;
    private TextView favoritesAllAppsLink;
    private LinearLayout favoritesGrid;

    private FrameLayout bottomDockWrap;
    private FrameLayout bottomDock;
    private LinearLayout dockRow;
    private ImageButton dockDrawerBtn;
    private ImageButton dockPortalBtn;

    // All-Apps Floating Glass Drawer
    private FrameLayout drawerOverlay;
    private LinearLayout drawerCard;
    private TextView drawerTitle;
    private TextView drawerDoneBtn;
    private LinearLayout drawerSearchBox;
    private ImageView drawerSearchIcon;
    private EditText drawerSearchInput;
    private ImageButton drawerSearchClearBtn;
    private TextView filterAllBtn;
    private TextView filterPinnedBtn;
    private TextView filterSystemBtn;
    private ScrollView drawerScroll;
    private LinearLayout drawerGrid;

    // Quick Controls Floating Glass Sheet
    private FrameLayout quickOverlay;
    private LinearLayout quickCard;
    private TextView quickTitle;
    private TextView quickDoneBtn;
    private TextView quickSummary;
    private TextView quickThemeLabel;
    private TextView quickThemeSystemBtn;
    private TextView quickThemeLightBtn;
    private TextView quickThemeDarkBtn;
    private TextView quickGlassLabel;
    private Switch quickReducedSwitch;
    private TextView quickDefaultHomeBtn;
    private TextView quickTerminalBtn;
    private TextView quickPortalBtn;
    private TextView quickWallpaperBtn;
    private TextView quickSysSettingsBtn;
    private volatile boolean wallpaperSyncRunning = false;

    // Long-Press App Action Glass Sheet
    private FrameLayout actionOverlay;
    private LinearLayout actionCard;
    private ImageView actionIcon;
    private TextView actionLabel;
    private TextView actionPkg;
    private TextView actionPinHomeBtn;
    private TextView actionPinDockBtn;
    private TextView actionInfoBtn;
    private TextView actionUninstallBtn;
    private TextView actionCancelBtn;

    private final Runnable captureRunnable = () -> {
        captureScheduled = false;
        captureBackdropNow();
    };

    private final Runnable drawerGlowRunnable = new Runnable() {
        @Override
        public void run() {
            if (!resumed || tokens == null || tokens.reducedTransparency) return;
            if (drawerOverlay == null || drawerOverlay.getVisibility() != View.VISIBLE || drawerGlowDrawable == null) {
                return;
            }
            glowAngleDeg = (glowAngleDeg + 4f) % 360f;
            drawerGlowDrawable.setAngleDeg(glowAngleDeg);
            uiHandler.postDelayed(this, 60);
        }
    };

    private final BroadcastReceiver dateReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (intent != null && Intent.ACTION_BATTERY_CHANGED.equals(intent.getAction())) {
                readBattery(intent);
            }
            refreshHeaderPill();
        }
    };

    private void readBattery(Intent intent) {
        if (intent == null) return;
        int level = intent.getIntExtra(android.os.BatteryManager.EXTRA_LEVEL, -1);
        int scale = intent.getIntExtra(android.os.BatteryManager.EXTRA_SCALE, -1);
        if (level >= 0 && scale > 0) batteryPct = Math.round(level * 100f / scale);
        int status = intent.getIntExtra(android.os.BatteryManager.EXTRA_STATUS, -1);
        batteryCharging = status == android.os.BatteryManager.BATTERY_STATUS_CHARGING
                || status == android.os.BatteryManager.BATTERY_STATUS_FULL;
    }

    /** Keep both island halves the same width so the camera cutout stays centred between them. */
    private void balanceIslandHalves() {
        if (headerLeftGroup == null || headerRightGroup == null) return;
        FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) headerPill.getLayoutParams();
        int gap = headerCutoutSpacer.getLayoutParams().width;
        int available = Math.min(tokens.topWidthPx, headerPillWrap.getWidth() - headerPillWrap.getPaddingLeft()
                - headerPillWrap.getPaddingRight());
        int padding = headerPill.getPaddingLeft() + headerPill.getPaddingRight();
        if (available <= gap + padding) return;
        headerLeftGroup.measure(View.MeasureSpec.UNSPECIFIED, View.MeasureSpec.UNSPECIFIED);
        headerRightGroup.measure(View.MeasureSpec.UNSPECIFIED, View.MeasureSpec.UNSPECIFIED);
        int width = LauncherModel.statusIslandWidth(available, gap, padding,
                headerLeftGroup.getMeasuredWidth(), headerRightGroup.getMeasuredWidth());
        if (lp.width != width) {
            lp.width = width;
            headerPill.setLayoutParams(lp);
        }
        headerPillWrap.post(this::updateHeaderTouchBounds);
    }

    private void updateHeaderTouchBounds() {
        if (headerSettings.getWidth() <= 0) return;
        android.graphics.Rect bounds = new android.graphics.Rect();
        headerSettings.getDrawingRect(bounds);
        headerPillWrap.offsetDescendantRectToMyCoords(headerSettings, bounds);
        int growth = Math.max(0, tokens.touchTargetPx - bounds.height());
        // Only extend vertically: the neighboring icons retain their own horizontal hit areas.
        bounds.top = Math.max(0, bounds.top - growth / 2);
        bounds.bottom = Math.min(headerPillWrap.getHeight(), bounds.bottom + (growth + 1) / 2);
        headerPillWrap.setTouchDelegate(new android.view.TouchDelegate(bounds, headerSettings));
    }

    private final ConnectivityManager.NetworkCallback defaultNetCallback =
            new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    uiHandler.post(HomeLauncherActivity.this::networkAvailable);
                }

                @Override
                public void onLost(Network network) {
                    uiHandler.post(HomeLauncherActivity.this::refreshNetworkState);
                }

                @Override
                public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) {
                    uiHandler.post(HomeLauncherActivity.this::refreshNetworkState);
                }
            };

    private final ConnectivityManager.NetworkCallback vpnNetCallback =
            new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    uiHandler.post(HomeLauncherActivity.this::networkAvailable);
                }

                @Override
                public void onLost(Network network) {
                    uiHandler.post(HomeLauncherActivity.this::refreshNetworkState);
                }
            };

    private final LauncherApps.Callback launcherAppsCallback = new LauncherApps.Callback() {
        @Override
        public void onPackageRemoved(String packageName, UserHandle user) {
            uiHandler.post(() -> {
                icons.evictPackage(packageName);
                reloadCatalogAndViews();
            });
        }

        @Override
        public void onPackageAdded(String packageName, UserHandle user) {
            uiHandler.post(() -> {
                icons.evictPackage(packageName);
                reloadCatalogAndViews();
            });
        }

        @Override
        public void onPackageChanged(String packageName, UserHandle user) {
            uiHandler.post(() -> {
                icons.evictPackage(packageName);
                reloadCatalogAndViews();
            });
        }

        @Override
        public void onPackagesAvailable(String[] packageNames, UserHandle user, boolean replacing) {
            uiHandler.post(() -> {
                for (String pkg : packageNames) icons.evictPackage(pkg);
                reloadCatalogAndViews();
            });
        }

        @Override
        public void onPackagesUnavailable(String[] packageNames, UserHandle user, boolean replacing) {
            uiHandler.post(() -> {
                for (String pkg : packageNames) icons.evictPackage(pkg);
                reloadCatalogAndViews();
            });
        }
    };

    private boolean firstFrameDrawn;
    private boolean launcherWallpaperAttempted;
    private static final long WALLPAPER_START_DEFER_MS = 250L;
    private final android.os.MessageQueue.IdleHandler startLauncherWallpaperWhenIdle = () -> {
        startLauncherWallpaper();
        return false;
    };
    private final Runnable enqueueLauncherWallpaperWhenIdle = () -> {
        if (canAnimateLauncherWallpaper()) android.os.Looper.myQueue().addIdleHandler(startLauncherWallpaperWhenIdle);
    };
    private boolean catalogLoading;
    private boolean catalogRefreshPending = true;
    private final java.util.concurrent.ExecutorService catalogExecutor =
            java.util.concurrent.Executors.newSingleThreadExecutor(r -> new Thread(() -> {
                Process.setThreadPriority(Process.THREAD_PRIORITY_BACKGROUND);
                r.run();
            }, "mios-launcher-catalog"));
    private final Runnable delayedWallpaperSync = () -> {
        if (resumed && firstFrameDrawn) syncSystemWallpaperAsync(false);
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        prefs = new PortalPreferences(this);
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        icons = new LauncherIcons(this);
        launcherApps = (LauncherApps) getSystemService(LAUNCHER_APPS_SERVICE);
        connectivityManager = (ConnectivityManager) getSystemService(CONNECTIVITY_SERVICE);

        buildUi();
        applyThemeAndGlass();
        setupInsets();
        registerBackHandler();
        // Give Android the first HOME frame before dock rebuild, Portal panel attach, package scan or glass capture.
        root.getViewTreeObserver().addOnDrawListener(new android.view.ViewTreeObserver.OnDrawListener() {
            @Override public void onDraw() {
                if (firstFrameDrawn) return;
                firstFrameDrawn = true;
                uiHandler.post(() -> {
                    if (root.getViewTreeObserver().isAlive()) {
                        root.getViewTreeObserver().removeOnDrawListener(this);
                    }
                    if (resumed && !isDestroyed()) activateLauncher();
                });
            }
        });
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
        MiOSThemeTokens refreshed = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        if (refreshed.isDark != tokens.isDark || refreshed.reducedTransparency != tokens.reducedTransparency) {
            tokens = refreshed;
            applyThemeAndGlass();
            rebuildAllAppViews();
        } else {
            tokens = refreshed;
        }
        if (portalPanel != null) portalPanel.setHostResumed(true);
        if (firstFrameDrawn) activateLauncher();
    }

    private void activateLauncher() {
        attachPortalPanel();
        rebuildDockPinnedApps();
        registerLauncherCallback();
        registerDynamicReceivers();
        if (catalogRefreshPending) reloadCatalogAndViews();
        refreshNetworkState();
        refreshHeaderPill();
        refreshDefaultHomeBanner();
        refreshHeroCards();
        updateQuickControlState();
        updateDrawerGlowSchedule();
        scheduleBackdropCapture(16);
        updateLauncherWallpaperSchedule();
        uiHandler.removeCallbacks(delayedWallpaperSync);
        uiHandler.postDelayed(delayedWallpaperSync, 1500);
    }

    @Override
    protected void onPause() {
        resumed = false;
        portalSwipeArmed = false;
        if (portalPanel != null) portalPanel.setHostResumed(false);
        uiHandler.removeCallbacks(delayedWallpaperSync);
        uiHandler.removeCallbacks(drawerGlowRunnable);
        uiHandler.removeCallbacks(captureRunnable);
        updateLauncherWallpaperSchedule();
        captureScheduled = false;
        unregisterDynamicReceivers();
        super.onPause();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        updateLauncherWallpaperSchedule();
    }

    private boolean canAnimateLauncherWallpaper() {
        return backdropView != null && tokens != null && !isFinishing() && !isDestroyed()
                && LauncherWallpaperPolicy.canAnimate(firstFrameDrawn, resumed, hasWindowFocus(),
                        tokens.reducedTransparency, Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU,
                        Build.VERSION.SDK_INT < Build.VERSION_CODES.O || ValueAnimator.areAnimatorsEnabled());
    }

    private void updateLauncherWallpaperSchedule() {
        uiHandler.removeCallbacks(enqueueLauncherWallpaperWhenIdle);
        android.os.Looper.myQueue().removeIdleHandler(startLauncherWallpaperWhenIdle);
        uiHandler.removeCallbacks(liveGlassRunnable);
        if (backdropView == null) return;
        if (!canAnimateLauncherWallpaper()) {
            backdropView.setAnimating(false);
            liveBackdropBmp = null;
        } else if (!launcherWallpaperAttempted) {
            // Draw and return the initial static HOME frame before compiling or submitting GPU work.
            uiHandler.postDelayed(enqueueLauncherWallpaperWhenIdle, WALLPAPER_START_DEFER_MS);
        } else {
            resumeLauncherWallpaper();
        }
    }

    private void startLauncherWallpaper() {
        if (launcherWallpaperAttempted || !canAnimateLauncherWallpaper()) return;
        launcherWallpaperAttempted = true;
        android.os.Trace.beginSection("MiOS_LauncherWallpaperInit");
        try {
            backdropView.setLiveEnabled(true);
        } finally {
            android.os.Trace.endSection();
        }
        resumeLauncherWallpaper();
    }

    private void resumeLauncherWallpaper() {
        if (!backdropView.isLive() || !canAnimateLauncherWallpaper()) {
            backdropView.setAnimating(false);
            return;
        }
        backdropView.setAnimating(true);
        uiHandler.postDelayed(liveGlassRunnable, LIVE_GLASS_INTERVAL_MS);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (intent != null && Intent.ACTION_MAIN.equals(intent.getAction())) {
            resetToRootHome();
        }
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        applyThemeAndGlass();
        rebuildAllAppViews();
        refreshHeaderPill();
        refreshDefaultHomeBanner();
        updateLauncherWallpaperSchedule();
        scheduleBackdropCapture(32);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_ROLE_HOME) {
            refreshDefaultHomeBanner();
            updateQuickControlState();
        }
    }

    @Override
    protected void onDestroy() {
        if (portalPanel != null) portalPanel.destroyBrowser();
        android.os.Looper.myQueue().removeIdleHandler(startLauncherWallpaperWhenIdle);
        uiHandler.removeCallbacksAndMessages(null);
        catalogExecutor.shutdownNow();
        unregisterDynamicReceivers();
        if (launcherCallbackRegistered && launcherApps != null) {
            try {
                launcherApps.unregisterCallback(launcherAppsCallback);
            } catch (RuntimeException ignored) {
                // Already unregistered.
            }
            launcherCallbackRegistered = false;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && backCallback != null) {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backCallback);
        }
        if (icons != null) {
            icons.shutdown();
        }
        for (int i = 0; i < backdropBuffers.length; i++) {
            if (backdropBuffers[i] != null) {
                backdropBuffers[i].recycle();
                backdropBuffers[i] = null;
                backdropCanvases[i] = null;
            }
        }
        super.onDestroy();
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_BACK) {
            handleBackPress();
            return true; // Root Home launcher never exits on Back.
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public Bitmap getBackdropBitmap() {
        Bitmap live = liveBackdropBmp;
        return live != null ? live : backdropBuffers[activeBackdropIndex];
    }

    @Override
    public float getBackdropScaleX() {
        Bitmap bmp = getBackdropBitmap();
        if (bmp == null || backdropLayer.getWidth() <= 0) return BACKDROP_SCALE;
        return (float) bmp.getWidth() / (float) backdropLayer.getWidth();
    }

    @Override
    public float getBackdropScaleY() {
        Bitmap bmp = getBackdropBitmap();
        if (bmp == null || backdropLayer.getHeight() <= 0) return BACKDROP_SCALE;
        return (float) bmp.getHeight() / (float) backdropLayer.getHeight();
    }

    private void registerBackHandler() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            backCallback = this::handleBackPress;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, backCallback);
        }
    }

    private boolean handleBackPress() {
        if (actionOverlay.getVisibility() == View.VISIBLE) {
            hideActionSheet();
            return true;
        }
        if (quickOverlay.getVisibility() == View.VISIBLE) {
            hideQuickControls();
            return true;
        }
        if (drawerOverlay.getVisibility() == View.VISIBLE) {
            hideDrawer();
            return true;
        }
        if (portalPanel != null && portalPanel.isOpen()) {
            if (imeVisible) {
                View focused = getCurrentFocus();
                if (focused != null) hideKeyboard(focused);
                return true;
            }
            closeLauncherPortal();
            return true;
        }
        if (homeSearchInput.getText() != null && homeSearchInput.getText().length() > 0) {
            homeSearchInput.setText("");
            homeSearchInput.clearFocus();
            hideKeyboard(homeSearchInput);
            return true;
        }
        if (homeSearchInput.hasFocus()) {
            homeSearchInput.clearFocus();
            hideKeyboard(homeSearchInput);
            return true;
        }
        return false;
    }

    private void resetToRootHome() {
        closeLauncherPortal();
        hideActionSheet();
        hideQuickControls();
        hideDrawer();
        if (homeSearchInput.getText() != null && homeSearchInput.getText().length() > 0) {
            homeSearchInput.setText("");
        }
        homeSearchInput.clearFocus();
        hideKeyboard(homeSearchInput);
        homeScroll.smoothScrollTo(0, 0);
        scheduleBackdropCapture(16);
    }

    private void registerLauncherCallback() {
        if (launcherApps != null && !launcherCallbackRegistered) {
            try {
                launcherApps.registerCallback(launcherAppsCallback, uiHandler);
                launcherCallbackRegistered = true;
            } catch (RuntimeException ignored) {
                // Safe fallback if service denies callback.
            }
        }
    }

    private void registerDynamicReceivers() {
        if (!dateReceiverRegistered) {
            IntentFilter filter = new IntentFilter(Intent.ACTION_DATE_CHANGED);
            filter.addAction(Intent.ACTION_TIME_TICK);
            filter.addAction(Intent.ACTION_TIME_CHANGED);
            filter.addAction(Intent.ACTION_TIMEZONE_CHANGED);
            filter.addAction(Intent.ACTION_BATTERY_CHANGED);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(dateReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(dateReceiver, filter);
            }
            dateReceiverRegistered = true;
        }
        if (!networkRegistered && connectivityManager != null) {
            try {
                connectivityManager.registerDefaultNetworkCallback(defaultNetCallback);
                NetworkRequest vpnReq = new NetworkRequest.Builder()
                        .addTransportType(NetworkCapabilities.TRANSPORT_VPN)
                        .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                        .build();
                connectivityManager.registerNetworkCallback(vpnReq, vpnNetCallback);
                networkRegistered = true;
            } catch (RuntimeException ignored) {
                networkRegistered = false;
            }
        }
    }

    private void unregisterDynamicReceivers() {
        if (dateReceiverRegistered) {
            try {
                unregisterReceiver(dateReceiver);
            } catch (IllegalArgumentException ignored) {
                // Already unregistered.
            }
            dateReceiverRegistered = false;
        }
        if (networkRegistered && connectivityManager != null) {
            try {
                connectivityManager.unregisterNetworkCallback(defaultNetCallback);
            } catch (RuntimeException ignored) {
                // Ignore stale callback.
            }
            try {
                connectivityManager.unregisterNetworkCallback(vpnNetCallback);
            } catch (RuntimeException ignored) {
                // Ignore stale callback.
            }
            networkRegistered = false;
        }
    }

    private void updateDrawerGlowSchedule() {
        uiHandler.removeCallbacks(drawerGlowRunnable);
        if (resumed && tokens != null && !tokens.reducedTransparency
                && drawerOverlay != null && drawerOverlay.getVisibility() == View.VISIBLE
                && drawerGlowDrawable != null) {
            uiHandler.postDelayed(drawerGlowRunnable, 60);
        }
    }

    private void scheduleBackdropCapture(long delayMs) {
        if (!firstFrameDrawn || !resumed) return;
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
        boolean captured = false;
        if (backdropView.isLive()) {
            // GPU path: a fresh immutable HARDWARE frame of the living wallpaper each time (no CPU readback, no tearing).
            try {
                Bitmap hw = backdropView.renderLiveBackdrop(bw, bh);
                if (hw != null) {
                    liveBackdropBmp = hw;
                    captured = true;
                }
            } catch (RuntimeException ignored) {
                liveBackdropBmp = null;
            }
        }
        if (!captured) {
            liveBackdropBmp = null;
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
            try {
                backCanvas.save();
                backCanvas.scale((float) bw / lw, (float) bh / lh);
                backdropView.draw(backCanvas);
                backCanvas.restore();
                backBmp.prepareToDraw();
                activeBackdropIndex = backIdx;
                captured = true;
            } catch (RuntimeException ignored) {
                // Safe fallback if canvas rejects capture.
            }
        }
        if (!captured) return;

        if (headerPill != null) headerPill.invalidate();
        if (defaultHomeBanner != null && defaultHomeBanner.getVisibility() == View.VISIBLE) {
            defaultHomeBanner.invalidate();
        }
        if (searchPill != null) searchPill.invalidate();
        if (searchResultsCard != null && searchResultsCard.getVisibility() == View.VISIBLE) {
            searchResultsCard.invalidate();
        }
        if (heroPortalCard != null) heroPortalCard.invalidate();
        if (heroVmCard != null) heroVmCard.invalidate();
        if (heroTailscaleCard != null) heroTailscaleCard.invalidate();
        if (bottomDock != null) bottomDock.invalidate();
        if (drawerOverlay != null && drawerOverlay.getVisibility() == View.VISIBLE) {
            drawerCard.invalidate();
        }
        if (quickOverlay != null && quickOverlay.getVisibility() == View.VISIBLE) {
            quickCard.invalidate();
        }
        if (actionOverlay != null && actionOverlay.getVisibility() == View.VISIBLE) {
            actionCard.invalidate();
        }
    }

    private void buildUi() {
        root = new FrameLayout(this);
        root.setFitsSystemWindows(false);

        backdropLayer = new FrameLayout(this);
        backdropView = new MiOSBackdropView(this, tokens);
        backdropView.requireActiveAnimationForLiveWallpaper();
        backdropLayer.addView(backdropView, matchParent());
        backdropLayer.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            if (r - l != or - ol || b - t != ob - ot) {
                scheduleBackdropCapture(16);
            }
        });
        root.addView(backdropLayer, matchParent());

        mainColumn = new LinearLayout(this);
        mainColumn.setOrientation(LinearLayout.VERTICAL);

        mainColumn.addView(buildHeaderPill());
        mainColumn.addView(buildHomeScroll(),
                new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        mainColumn.addView(buildBottomDock(),
                new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        root.addView(mainColumn, matchParent());
        root.addView(buildDrawerOverlay(), matchParent());
        root.addView(buildQuickOverlay(), matchParent());
        root.addView(buildActionOverlay(), matchParent());

        setContentView(root);
    }

    /** Attach the lazy Portal panel after the first HOME frame so Pixel pre-attach stays under the start timeout. */
    private void attachPortalPanel() {
        if (portalPanel != null || root == null) return;
        portalPanel = new LauncherPortalPanel(this, prefs, tokens, root, this, this::openUrlInPortal,
                () -> backdropView.isLive());
        // The first-draw callback can attach after onResume has already run.
        // Inherit its current state before any first-swipe load can be scheduled.
        portalPanel.setHostResumed(resumed);
        root.addView(portalPanel, matchParent());
    }

    private FrameLayout buildHeaderPill() {
        headerPillWrap = new FrameLayout(this);
        headerPill = new LinearLayout(this);
        headerPill.setOrientation(LinearLayout.HORIZONTAL);
        headerPill.setGravity(Gravity.CENTER_VERTICAL);
        headerPill.setClickable(true);
        headerPill.setFocusable(true);
        headerPill.setContentDescription(getString(R.string.launcher_dock_quick));
        headerPill.setOnClickListener(v -> showQuickControls());

        headerTitleText = new TextView(this);
        headerTitleText.setTypeface(Typeface.DEFAULT_BOLD);
        headerTitleText.setSingleLine(true);
        headerTitleText.setEllipsize(TextUtils.TruncateAt.END);

        headerNetIcon = new ImageView(this);
        headerNetIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);

        headerNotifications = makeIconButton(getString(R.string.launcher_notification_settings),
                v -> openNotificationSettings());
        headerSettings = makeIconButton(getString(R.string.launcher_dock_quick), v -> showQuickControls());
        headerPower = makeIconButton(getString(R.string.launcher_power_settings),
                v -> openAndroidSettings(Settings.ACTION_BATTERY_SAVER_SETTINGS));

        headerClockText = new TextView(this);
        headerClockText.setTypeface(Typeface.DEFAULT_BOLD);
        headerClockText.setSingleLine(true);
        headerBatteryText = new TextView(this);
        headerBatteryText.setTypeface(Typeface.DEFAULT_BOLD);
        headerBatteryText.setSingleLine(true);

        // Desktop top island (PanelWindow.qml status island) in the status-bar row: the left half and the right half
        // sit either side of the camera cutout, held equal so the cutout stays centred in the island.
        headerLeftGroup = new LinearLayout(this);
        headerLeftGroup.setOrientation(LinearLayout.HORIZONTAL);
        headerLeftGroup.setGravity(Gravity.CENTER_VERTICAL | Gravity.END);
        headerRightGroup = new LinearLayout(this);
        headerRightGroup.setOrientation(LinearLayout.HORIZONTAL);
        headerRightGroup.setGravity(Gravity.CENTER_VERTICAL | Gravity.START);
        headerCutoutSpacer = new View(this);

        headerLeftGroup.addView(headerNetIcon);
        headerLeftGroup.addView(headerBatteryText);
        headerLeftGroup.addView(headerTitleText);
        headerLeftGroup.addView(headerClockText);
        headerRightGroup.addView(headerNotifications);
        headerRightGroup.addView(headerSettings);
        headerRightGroup.addView(headerPower);

        headerPill.addView(headerLeftGroup, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        headerPill.addView(headerCutoutSpacer, new LinearLayout.LayoutParams(0, 1));
        headerPill.addView(headerRightGroup, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        headerPillWrap.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> balanceIslandHalves());

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_HORIZONTAL);
        headerPillWrap.addView(headerPill, lp);
        return headerPillWrap;
    }

    private ScrollView buildHomeScroll() {
        homeScroll = new ScrollView(this);
        homeScroll.setVerticalScrollBarEnabled(false);
        homeScroll.setOverScrollMode(View.OVER_SCROLL_NEVER);
        homeScroll.setFillViewport(true);
        homeScroll.setOnTouchListener((v, event) -> handleHomeSwipeGesture(event));

        FrameLayout centerWrap = new FrameLayout(this);
        homeContent = new LinearLayout(this);
        homeContent.setOrientation(LinearLayout.VERTICAL);

        // Conditional 1-tap "Set MiOS as Default Home Screen" glass banner (auto-hides once default)
        defaultHomeBanner = new LinearLayout(this);
        defaultHomeBanner.setOrientation(LinearLayout.HORIZONTAL);
        defaultHomeBanner.setGravity(Gravity.CENTER_VERTICAL);
        defaultHomeBanner.setClickable(true);
        defaultHomeBanner.setFocusable(true);
        defaultHomeBanner.setOnClickListener(v -> requestDefaultHome());

        defaultHomeBannerIcon = new ImageView(this);
        defaultHomeBannerIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);
        defaultHomeBannerText = new TextView(this);
        defaultHomeBannerText.setText(R.string.launcher_default_home_banner);
        defaultHomeBannerText.setTypeface(Typeface.DEFAULT_BOLD);
        defaultHomeBannerText.setSingleLine(true);
        defaultHomeBannerText.setEllipsize(TextUtils.TruncateAt.END);
        defaultHomeBannerChevron = new ImageView(this);
        defaultHomeBannerChevron.setScaleType(ImageView.ScaleType.CENTER_INSIDE);

        defaultHomeBanner.addView(defaultHomeBannerIcon);
        defaultHomeBanner.addView(defaultHomeBannerText,
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        defaultHomeBanner.addView(defaultHomeBannerChevron);

        // Universal Search & Command Pill
        searchPill = new LinearLayout(this);
        searchPill.setOrientation(LinearLayout.HORIZONTAL);
        searchPill.setGravity(Gravity.CENTER_VERTICAL);

        searchIcon = new ImageView(this);
        searchIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);

        homeSearchInput = new EditText(this);
        homeSearchInput.setSingleLine(true);
        homeSearchInput.setBackground(null);
        homeSearchInput.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        homeSearchInput.setImeOptions(EditorInfo.IME_ACTION_GO);
        homeSearchInput.setHint(R.string.launcher_search_hint);
        homeSearchInput.setOnEditorActionListener((v, actionId, event) -> {
            if (actionId == EditorInfo.IME_ACTION_GO
                    || actionId == EditorInfo.IME_ACTION_SEARCH
                    || (event != null && event.getKeyCode() == KeyEvent.KEYCODE_ENTER
                    && event.getAction() == KeyEvent.ACTION_DOWN)) {
                submitHomeSearch();
                return true;
            }
            return false;
        });
        homeSearchInput.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {
            }

            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {
            }

            @Override
            public void afterTextChanged(Editable s) {
                String q = s == null ? "" : s.toString();
                homeSearchClearBtn.setVisibility(q.isEmpty() ? View.GONE : View.VISIBLE);
                rebuildInlineSearchResults(q);
            }
        });

        homeSearchClearBtn = makeIconButton(getString(R.string.action_cancel), v -> {
            homeSearchInput.setText("");
            homeSearchInput.clearFocus();
            hideKeyboard(homeSearchInput);
        });
        homeSearchClearBtn.setVisibility(View.GONE);

        searchPill.addView(searchIcon);
        searchPill.addView(homeSearchInput, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        searchPill.addView(homeSearchClearBtn);

        searchResultsCard = new LinearLayout(this);
        searchResultsCard.setOrientation(LinearLayout.VERTICAL);
        searchResultsCard.setVisibility(View.GONE);

        // Dedicated MiOS Mesh Hero Cards (Portal Browser, Linux VM, Tailscale)
        heroRow = new LinearLayout(this);
        heroRow.setOrientation(LinearLayout.HORIZONTAL);
        heroRow.setGravity(Gravity.CENTER_VERTICAL);

        heroPortalCard = makeHeroCard(v -> launchPortalBrowser());
        heroPortalIcon = (ImageView) heroPortalCard.getChildAt(0);
        heroPortalTitle = (TextView) heroPortalCard.getChildAt(1);
        heroPortalBadge = (TextView) heroPortalCard.getChildAt(2);
        heroPortalTitle.setText(R.string.launcher_hero_portal);
        heroPortalBadge.setText(R.string.launcher_hero_portal_sub);

        heroVmCard = makeHeroCard(v -> launchPackageOrToast(LauncherModel.TERMINAL_PACKAGE));
        heroVmIcon = (ImageView) heroVmCard.getChildAt(0);
        heroVmTitle = (TextView) heroVmCard.getChildAt(1);
        heroVmBadge = (TextView) heroVmCard.getChildAt(2);
        heroVmTitle.setText(R.string.launcher_hero_vm);

        heroTailscaleCard = makeHeroCard(v -> launchPackageOrToast(LauncherModel.TAILSCALE_PACKAGE));
        heroTailscaleIcon = (ImageView) heroTailscaleCard.getChildAt(0);
        heroTailscaleTitle = (TextView) heroTailscaleCard.getChildAt(1);
        heroTailscaleBadge = (TextView) heroTailscaleCard.getChildAt(2);
        heroTailscaleTitle.setText(R.string.launcher_hero_tailscale);

        heroRow.addView(heroPortalCard, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        heroRow.addView(heroVmCard, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        heroRow.addView(heroTailscaleCard, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        // Favorites header + grid
        favoritesHeaderRow = new LinearLayout(this);
        favoritesHeaderRow.setOrientation(LinearLayout.HORIZONTAL);
        favoritesHeaderRow.setGravity(Gravity.CENTER_VERTICAL);

        favoritesHeading = new TextView(this);
        favoritesHeading.setText(R.string.launcher_favorites_heading);
        favoritesHeading.setTypeface(Typeface.DEFAULT_BOLD);

        favoritesAllAppsLink = new TextView(this);
        favoritesAllAppsLink.setText(R.string.launcher_drawer_title);
        favoritesAllAppsLink.setTypeface(Typeface.DEFAULT_BOLD);
        favoritesAllAppsLink.setClickable(true);
        favoritesAllAppsLink.setFocusable(true);
        favoritesAllAppsLink.setOnClickListener(v -> showDrawer());

        favoritesHeaderRow.addView(favoritesHeading,
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        favoritesHeaderRow.addView(favoritesAllAppsLink);

        favoritesGrid = new LinearLayout(this);
        favoritesGrid.setOrientation(LinearLayout.VERTICAL);

        homeContent.addView(defaultHomeBanner);
        // Desktop parity: the home surface is the living wallpaper alone. Search and apps live in the dock's
        // expanded drawer; the status island sits on top and the dock at the bottom.
        homeContent.addView(searchResultsCard);
        // No Favorites grid: apps live in the dock and its expanded drawer, as on the desktop.

        FrameLayout.LayoutParams contentLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_HORIZONTAL);
        centerWrap.addView(homeContent, contentLp);
        homeScroll.addView(centerWrap, matchParent());
        return homeScroll;
    }

    private LinearLayout makeHeroCard(View.OnClickListener listener) {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setGravity(Gravity.CENTER_HORIZONTAL);
        card.setClickable(true);
        card.setFocusable(true);
        card.setOnClickListener(listener);

        ImageView icon = new ImageView(this);
        icon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);

        TextView title = new TextView(this);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setSingleLine(true);
        title.setEllipsize(TextUtils.TruncateAt.END);
        title.setGravity(Gravity.CENTER);

        TextView badge = new TextView(this);
        badge.setSingleLine(true);
        badge.setEllipsize(TextUtils.TruncateAt.END);
        badge.setGravity(Gravity.CENTER);
        badge.setTypeface(Typeface.DEFAULT_BOLD);

        card.addView(icon);
        card.addView(title);
        card.addView(badge);
        return card;
    }

    private FrameLayout buildBottomDock() {
        bottomDockWrap = new FrameLayout(this);
        bottomDock = new FrameLayout(this);

        dockRow = new LinearLayout(this);
        dockRow.setOrientation(LinearLayout.HORIZONTAL);
        dockRow.setGravity(Gravity.CENTER_VERTICAL);

        dockDrawerBtn = makeIconButton(getString(R.string.launcher_dock_drawer), v -> {
            if (drawerOverlay.getVisibility() == View.VISIBLE) {
                hideDrawer();
            } else {
                showDrawer();
            }
        });
        dockPortalBtn = makeIconButton(getString(R.string.launcher_dock_portal), v -> launchPortalBrowser());
        bottomDock.addView(dockRow, matchParent());
        FrameLayout.LayoutParams dockLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, tokens.dockHeightPx, Gravity.CENTER_HORIZONTAL);
        bottomDockWrap.addView(bottomDock, dockLp);
        return bottomDockWrap;
    }

    private FrameLayout buildDrawerOverlay() {
        drawerOverlay = new FrameLayout(this);
        drawerOverlay.setVisibility(View.GONE);
        drawerOverlay.setClickable(true);
        drawerOverlay.setOnClickListener(v -> hideDrawer());

        drawerCard = new LinearLayout(this);
        drawerCard.setOrientation(LinearLayout.VERTICAL);
        drawerCard.setClickable(true);

        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        drawerTitle = new TextView(this);
        drawerTitle.setTypeface(Typeface.DEFAULT_BOLD);
        drawerDoneBtn = makePillButton(getString(R.string.action_done), v -> hideDrawer());

        header.addView(drawerTitle, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        header.addView(drawerDoneBtn);

        drawerSearchBox = new LinearLayout(this);
        drawerSearchBox.setOrientation(LinearLayout.HORIZONTAL);
        drawerSearchBox.setGravity(Gravity.CENTER_VERTICAL);

        drawerSearchIcon = new ImageView(this);
        drawerSearchIcon.setScaleType(ImageView.ScaleType.CENTER_INSIDE);

        drawerSearchInput = new EditText(this);
        drawerSearchInput.setSingleLine(true);
        drawerSearchInput.setBackground(null);
        drawerSearchInput.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        drawerSearchInput.setImeOptions(EditorInfo.IME_ACTION_SEARCH);
        drawerSearchInput.setHint(R.string.launcher_drawer_search_hint);
        drawerSearchInput.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {
            }

            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {
            }

            @Override
            public void afterTextChanged(Editable s) {
                drawerSearchClearBtn.setVisibility(s == null || s.length() == 0 ? View.GONE : View.VISIBLE);
                rebuildDrawerGrid();
            }
        });

        drawerSearchClearBtn = makeIconButton(getString(R.string.action_cancel), v -> drawerSearchInput.setText(""));
        drawerSearchClearBtn.setVisibility(View.GONE);

        drawerSearchBox.addView(drawerSearchIcon);
        drawerSearchBox.addView(drawerSearchInput,
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        drawerSearchBox.addView(drawerSearchClearBtn);

        LinearLayout filterRow = new LinearLayout(this);
        filterRow.setOrientation(LinearLayout.HORIZONTAL);
        filterAllBtn = makePillButton(getString(R.string.launcher_filter_all),
                v -> setDrawerFilter(LauncherModel.FilterMode.ALL));
        filterPinnedBtn = makePillButton(getString(R.string.launcher_filter_pinned),
                v -> setDrawerFilter(LauncherModel.FilterMode.PINNED));
        filterSystemBtn = makePillButton(getString(R.string.launcher_filter_mios_system),
                v -> setDrawerFilter(LauncherModel.FilterMode.MIOS_AND_SYSTEM));
        filterSystemBtn.setEllipsize(TextUtils.TruncateAt.END);
        filterRow.addView(filterAllBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        filterRow.addView(filterPinnedBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        filterRow.addView(filterSystemBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.3f));

        drawerScroll = new ScrollView(this);
        drawerScroll.setVerticalScrollBarEnabled(false);
        drawerGrid = new LinearLayout(this);
        drawerGrid.setOrientation(LinearLayout.VERTICAL);
        drawerScroll.addView(drawerGrid,
                new ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        drawerCard.addView(header);
        drawerCard.addView(drawerSearchBox);
        drawerCard.addView(filterRow);
        drawerCard.addView(drawerScroll,
                new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        drawerOverlay.addView(drawerCard, matchParent());
        return drawerOverlay;
    }

    private FrameLayout buildQuickOverlay() {
        quickOverlay = new FrameLayout(this);
        quickOverlay.setVisibility(View.GONE);
        quickOverlay.setClickable(true);
        quickOverlay.setOnClickListener(v -> hideQuickControls());

        quickCard = new LinearLayout(this);
        quickCard.setOrientation(LinearLayout.VERTICAL);
        quickCard.setClickable(true);

        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        quickTitle = new TextView(this);
        quickTitle.setText(R.string.launcher_quick_title);
        quickTitle.setTypeface(Typeface.DEFAULT_BOLD);
        quickDoneBtn = makePillButton(getString(R.string.action_done), v -> hideQuickControls());
        header.addView(quickTitle, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        header.addView(quickDoneBtn);

        quickSummary = new TextView(this);
        quickSummary.setSingleLine(true);
        quickSummary.setEllipsize(TextUtils.TruncateAt.END);

        quickThemeLabel = new TextView(this);
        quickThemeLabel.setText(R.string.settings_theme_label);

        LinearLayout themeRow = new LinearLayout(this);
        themeRow.setOrientation(LinearLayout.HORIZONTAL);
        quickThemeSystemBtn = makePillButton(getString(R.string.settings_theme_system),
                v -> selectThemeMode(PortalPreferences.ThemeMode.SYSTEM));
        quickThemeLightBtn = makePillButton(getString(R.string.settings_theme_light),
                v -> selectThemeMode(PortalPreferences.ThemeMode.LIGHT));
        quickThemeDarkBtn = makePillButton(getString(R.string.settings_theme_dark),
                v -> selectThemeMode(PortalPreferences.ThemeMode.DARK));
        themeRow.addView(quickThemeSystemBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        themeRow.addView(quickThemeLightBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        themeRow.addView(quickThemeDarkBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        LinearLayout glassRow = new LinearLayout(this);
        glassRow.setOrientation(LinearLayout.HORIZONTAL);
        glassRow.setGravity(Gravity.CENTER_VERTICAL);
        quickGlassLabel = new TextView(this);
        quickGlassLabel.setText(R.string.settings_reduced_transparency);
        quickReducedSwitch = new Switch(this);
        quickReducedSwitch.setOnCheckedChangeListener((buttonView, isChecked) -> {
            if (isChecked != prefs.isReducedTransparency()) {
                applyReducedTransparency(isChecked);
            }
        });
        glassRow.addView(quickGlassLabel, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        glassRow.addView(quickReducedSwitch);

        quickDefaultHomeBtn = makePillButton(getString(R.string.launcher_set_default_home), v -> {
            hideQuickControls();
            requestDefaultHome();
        });

        LinearLayout launchRow = new LinearLayout(this);
        launchRow.setOrientation(LinearLayout.HORIZONTAL);
        quickTerminalBtn = makePillButton(getString(R.string.launcher_launch_terminal), v -> {
            hideQuickControls();
            launchPackageOrToast(LauncherModel.TERMINAL_PACKAGE);
        });
        quickPortalBtn = makePillButton(getString(R.string.launcher_hero_portal), v -> {
            hideQuickControls();
            launchPortalBrowser();
        });
        quickTerminalBtn.setEllipsize(TextUtils.TruncateAt.END);
        quickPortalBtn.setEllipsize(TextUtils.TruncateAt.END);
        launchRow.addView(quickTerminalBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.2f));
        launchRow.addView(quickPortalBtn, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        quickWallpaperBtn = makePillButton(getString(R.string.launcher_refresh_wallpaper), v -> {
            hideQuickControls();
            syncSystemWallpaperAsync(true);
        });
        quickSysSettingsBtn = makePillButton(getString(R.string.launcher_system_settings), v -> {
            hideQuickControls();
            openSystemSettings();
        });

        quickCard.addView(header);
        quickCard.addView(quickSummary);
        quickCard.addView(quickThemeLabel);
        quickCard.addView(themeRow);
        quickCard.addView(glassRow);
        quickCard.addView(quickDefaultHomeBtn);
        quickCard.addView(launchRow);
        quickCard.addView(quickWallpaperBtn);
        quickCard.addView(quickSysSettingsBtn);

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM);
        quickOverlay.addView(quickCard, lp);
        return quickOverlay;
    }

    private FrameLayout buildActionOverlay() {
        actionOverlay = new FrameLayout(this);
        actionOverlay.setVisibility(View.GONE);
        actionOverlay.setClickable(true);
        actionOverlay.setOnClickListener(v -> hideActionSheet());

        actionCard = new LinearLayout(this);
        actionCard.setOrientation(LinearLayout.VERTICAL);
        actionCard.setClickable(true);

        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        actionIcon = new ImageView(this);
        actionIcon.setScaleType(ImageView.ScaleType.FIT_CENTER);

        LinearLayout meta = new LinearLayout(this);
        meta.setOrientation(LinearLayout.VERTICAL);
        actionLabel = new TextView(this);
        actionLabel.setTypeface(Typeface.DEFAULT_BOLD);
        actionLabel.setSingleLine(true);
        actionLabel.setEllipsize(TextUtils.TruncateAt.END);
        actionPkg = new TextView(this);
        actionPkg.setSingleLine(true);
        actionPkg.setEllipsize(TextUtils.TruncateAt.MIDDLE);
        meta.addView(actionLabel);
        meta.addView(actionPkg);

        header.addView(actionIcon);
        header.addView(meta, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        actionPinHomeBtn = makePillButton(getString(R.string.launcher_pin_home), v -> togglePinHomeSelected());
        actionPinDockBtn = makePillButton(getString(R.string.launcher_pin_dock), v -> togglePinDockSelected());
        actionInfoBtn = makePillButton(getString(R.string.launcher_app_info), v -> openSelectedAppInfo());
        actionUninstallBtn = makePillButton(getString(R.string.launcher_uninstall), v -> uninstallSelectedApp());
        actionCancelBtn = makePillButton(getString(R.string.action_cancel), v -> hideActionSheet());

        actionCard.addView(header);
        actionCard.addView(actionPinHomeBtn);
        actionCard.addView(actionPinDockBtn);
        actionCard.addView(actionInfoBtn);
        actionCard.addView(actionUninstallBtn);
        actionCard.addView(actionCancelBtn);

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM);
        actionOverlay.addView(actionCard, lp);
        return actionOverlay;
    }

    @SuppressWarnings("deprecation")
    private void applyThemeAndGlass() {
        Window window = getWindow();
        if (window != null) {
            // Never flash black: the window behind the living wallpaper is its graded base colour.
            window.setBackgroundDrawable(new android.graphics.drawable.ColorDrawable(
                    tokens.isDark ? 0xFF0F0C31 : tokens.pageBg));
            window.setStatusBarColor(Color.TRANSPARENT);
            window.setNavigationBarColor(Color.TRANSPARENT);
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
                    // Desktop parity: the MiOS top island is the status bar on the home screen (swipe down shows
                    // Android's bar transiently for notifications).
                    ctrl.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                    ctrl.hide(WindowInsets.Type.statusBars());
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
            applyWindowBlur(anyOverlayVisible());
        }

        backdropView.applyTokens(tokens);
        if (portalPanel != null) portalPanel.applyTokens(tokens);
        int edge = Math.round(tokens.edgeMarginPx);
        int inset = Math.round(tokens.insetPx);
        int gap = tokens.gapPx;
        int pinnedGap = Math.round(tokens.panelPinnedGapPx);
        int touch = tokens.touchTargetPx;
        float scrimAlpha = tokens.shellScrimPct / 100f;
        int screenW = getResources().getDisplayMetrics().widthPixels;
        int maxContentW = tokens.topWidthPx;
        boolean landscape = isLandscape();

        // PanelWindow.qml: Glass.bar, corner(bar), inset and inter-item gap.
        // Touch clearance is outside the drawable; a camera never makes the glass taller.
        int barHeight = tokens.topHeightPx;
        int islandGap = Math.round(tokens.edgeMarginPx);
        int barPad = Math.round(tokens.insetPx);
        int cameraGap = cutoutWidthPx > 0 ? cutoutWidthPx + 2 * barPad : islandGap;
        int topSpace = Math.max(islandGap, (cutoutBottomPx - barHeight) / 2);
        int bottomSpace = Math.max(islandGap, tokens.touchTargetPx - barHeight - topSpace);
        headerPillWrap.setPadding(islandGap, topSpace, islandGap, bottomSpace);
        FrameLayout.LayoutParams hpLp = (FrameLayout.LayoutParams) headerPill.getLayoutParams();
        hpLp.height = barHeight;
        hpLp.gravity = Gravity.TOP | Gravity.CENTER_HORIZONTAL;
        headerPill.setLayoutParams(hpLp);
        headerPill.setBackground(new MiOSGlassLayerDrawable(headerPill, root, tokens,
                MiOSGlassDrawable.Variant.STANDARD,
                LauncherModel.statusIslandRadius(tokens.cornerRadiusPx, barHeight), this));
        headerPill.setPaddingRelative(barPad, 0, barPad, 0);
        headerPill.setMinimumHeight(0);

        LinearLayout.LayoutParams cutLp = (LinearLayout.LayoutParams) headerCutoutSpacer.getLayoutParams();
        cutLp.width = cameraGap;
        headerCutoutSpacer.setLayoutParams(cutLp);
        headerTitleText.setVisibility(showStatus(R.bool.mios_launcher_show_date));
        headerClockText.setVisibility(showStatus(R.bool.mios_launcher_show_clock));
        headerBatteryText.setVisibility(showStatus(R.bool.mios_launcher_show_batteries));
        headerNetIcon.setVisibility(showStatus(R.bool.mios_launcher_show_network));
        headerNotifications.setVisibility(showStatus(R.bool.mios_launcher_show_notifications));
        headerPower.setVisibility(showStatus(R.bool.mios_launcher_show_power));

        int miniIcon = Math.max(1, barHeight - 2 * barPad);
        headerNetIcon.setLayoutParams(new LinearLayout.LayoutParams(miniIcon, miniIcon));
        boolean previousItem = headerNetIcon.getVisibility() == View.VISIBLE;
        for (TextView text : new TextView[]{headerBatteryText, headerTitleText, headerClockText}) {
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            // Start margin is between consecutive visible items, including battery + clock.
            if (previousItem) lp.setMarginStart(islandGap);
            text.setLayoutParams(lp);
            text.setIncludeFontPadding(false);
            text.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
            text.setTextColor(text == headerTitleText ? tokens.textSecondary : tokens.textPrimary);
            if (text.getVisibility() == View.VISIBLE) previousItem = true;
        }
        for (ImageButton button : new ImageButton[]{headerNotifications, headerSettings, headerPower}) {
            button.setBackground(null);
            button.setLayoutParams(new LinearLayout.LayoutParams(barHeight, barHeight));
            button.setPadding(barPad, barPad, barPad, barPad);
        }
        headerNotifications.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.BELL, tokens.textPrimary));
        headerSettings.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.SLIDERS, tokens.textPrimary));
        headerPower.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.POWER, tokens.textPrimary));
        headerPillWrap.post(this::balanceIslandHalves);

        // Home Scroll Content width & spacing
        FrameLayout.LayoutParams contentLp = (FrameLayout.LayoutParams) homeContent.getLayoutParams();
        contentLp.width = screenW > maxContentW + gap * 2 ? maxContentW : ViewGroup.LayoutParams.MATCH_PARENT;
        homeContent.setLayoutParams(contentLp);
        homeContent.setPadding(gap, edge, gap, gap);

        // Conditional Default Home Banner
        defaultHomeBanner.setBackground(new MiOSGlassLayerDrawable(
                defaultHomeBanner, root, tokens, MiOSGlassDrawable.Variant.ACTIVE_TAB, tokens.cornerRadiusSmPx, this));
        defaultHomeBanner.setPadding(inset * 2 + pinnedGap, edge, inset * 2, edge);
        defaultHomeBanner.setMinimumHeight(touch);
        LinearLayout.LayoutParams dhbLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        dhbLp.bottomMargin = edge + inset;
        defaultHomeBanner.setLayoutParams(dhbLp);
        LinearLayout.LayoutParams dhbIconLp = new LinearLayout.LayoutParams(
                Math.round(tokens.dp(18f)), Math.round(tokens.dp(18f)));
        dhbIconLp.setMarginEnd(edge);
        defaultHomeBannerIcon.setLayoutParams(dhbIconLp);
        defaultHomeBannerIcon.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.HOME_OS, tokens.accent));
        defaultHomeBannerText.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        defaultHomeBannerText.setTextColor(tokens.textPrimary);
        int chevSize = Math.round(tokens.dp(14f));
        LinearLayout.LayoutParams dhbChevLp = new LinearLayout.LayoutParams(chevSize, chevSize);
        dhbChevLp.setMarginStart(edge);
        defaultHomeBannerChevron.setLayoutParams(dhbChevLp);
        defaultHomeBannerChevron.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.HOME_OS, tokens.accent));

        // Universal Search Pill
        searchPill.setBackground(new MiOSGlassLayerDrawable(
                searchPill, root, tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusPx, this));
        searchPill.setPadding(inset * 2, pinnedGap, inset, pinnedGap);
        searchPill.setMinimumHeight(Math.max(touch, tokens.fieldHeightPx + tokens.dp(8f)));
        LinearLayout.LayoutParams spLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        spLp.bottomMargin = edge + inset;
        searchPill.setLayoutParams(spLp);

        int sIconSize = Math.round(tokens.portalRadiusPx);
        LinearLayout.LayoutParams sIconLp = new LinearLayout.LayoutParams(sIconSize, sIconSize);
        sIconLp.setMarginEnd(edge);
        searchIcon.setLayoutParams(sIconLp);
        searchIcon.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.SEARCH, tokens.textSecondary));

        homeSearchInput.setTextColor(tokens.textPrimary);
        homeSearchInput.setHintTextColor(tokens.textSecondary);
        homeSearchInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        homeSearchInput.setMinimumHeight(touch - tokens.dp(4f));

        int clearSize = tokens.rowHeightPx;
        homeSearchClearBtn.setLayoutParams(new LinearLayout.LayoutParams(clearSize, clearSize));
        homeSearchClearBtn.setBackgroundColor(Color.TRANSPARENT);
        homeSearchClearBtn.setPadding(inset, inset, inset, inset);
        homeSearchClearBtn.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.CLOSE, tokens.textSecondary));

        searchResultsCard.setBackground(new MiOSGlassLayerDrawable(
                searchResultsCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        searchResultsCard.setPadding(edge, edge, edge, edge);
        LinearLayout.LayoutParams srLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        srLp.bottomMargin = edge + inset;
        searchResultsCard.setLayoutParams(srLp);

        // MiOS Mesh Hero Cards
        LinearLayout.LayoutParams heroRowLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        heroRowLp.bottomMargin = landscape ? edge : gap;
        heroRow.setLayoutParams(heroRowLp);
        int heroPadV = landscape ? edge + inset : edge + inset * 2;
        int heroIconSize = Math.round(tokens.dp(landscape ? 24f : 28f));
        LinearLayout[] heroCards = {heroPortalCard, heroVmCard, heroTailscaleCard};
        ImageView[] heroIcons = {heroPortalIcon, heroVmIcon, heroTailscaleIcon};
        TextView[] heroTitles = {heroPortalTitle, heroVmTitle, heroTailscaleTitle};
        TextView[] heroBadges = {heroPortalBadge, heroVmBadge, heroTailscaleBadge};
        for (int i = 0; i < heroCards.length; i++) {
            LinearLayout card = heroCards[i];
            card.setBackground(new MiOSGlassLayerDrawable(
                    card, root, tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusSmPx, this));
            card.setPadding(edge, heroPadV, edge, heroPadV);
            LinearLayout.LayoutParams clp = (LinearLayout.LayoutParams) card.getLayoutParams();
            clp.setMarginStart(i == 0 ? 0 : inset);
            clp.setMarginEnd(i == heroCards.length - 1 ? 0 : inset);
            card.setLayoutParams(clp);

            LinearLayout.LayoutParams ilp = new LinearLayout.LayoutParams(heroIconSize, heroIconSize);
            ilp.bottomMargin = inset;
            heroIcons[i].setLayoutParams(ilp);

            heroTitles[i].setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            heroTitles[i].setTextColor(tokens.textPrimary);
            heroBadges[i].setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
            heroBadges[i].setPadding(edge, pinnedGap, edge, pinnedGap);
            LinearLayout.LayoutParams blp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            blp.topMargin = pinnedGap * 2;
            heroBadges[i].setLayoutParams(blp);
        }
        refreshHeroCards();

        // Favorites header
        LinearLayout.LayoutParams fhLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        fhLp.bottomMargin = edge;
        favoritesHeaderRow.setLayoutParams(fhLp);
        favoritesHeading.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        favoritesHeading.setTextColor(tokens.textSecondary);
        favoritesAllAppsLink.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        favoritesAllAppsLink.setTextColor(tokens.accent);
        favoritesAllAppsLink.setPadding(edge, pinnedGap * 2, 0, pinnedGap * 2);

        // Desktop dock: one floating glass bar hugging its icons, centred (Sidebar.qml / DockExpanded.qml)
        bottomDockWrap.setPadding(edge, pinnedGap * 2, edge, edge);
        FrameLayout.LayoutParams dockLp = (FrameLayout.LayoutParams) bottomDock.getLayoutParams();
        dockLp.width = ViewGroup.LayoutParams.WRAP_CONTENT;
        dockLp.height = tokens.dockHeightPx;
        dockLp.gravity = Gravity.CENTER_HORIZONTAL;
        bottomDock.setLayoutParams(dockLp);
        bottomDock.setBackground(new MiOSGlassLayerDrawable(
                bottomDock, root, tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusPx, this));
        bottomDock.setPadding(inset * 2, 0, inset * 2, 0);

        drawerGlowDrawable = BrowserChromeIcons.agentGlowRing(tokens, tokens.cornerRadiusSmPx);
        updateDrawerGlowState();
        dockDrawerBtn.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.DRAWER_GRID, tokens.textPrimary));
        dockPortalBtn.setBackground(null);
        dockPortalBtn.setImageResource(R.mipmap.ic_launcher_foreground);

        // All-Apps Drawer
        drawerOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        drawerCard.setBackground(new MiOSGlassLayerDrawable(
                drawerCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        drawerCard.setPadding(gap, edge + inset, gap, edge + inset);
        drawerTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        drawerTitle.setTextColor(tokens.textPrimary);
        stylePill(drawerDoneBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);

        drawerSearchBox.setBackground(new MiOSGlassDrawable(
                tokens, MiOSGlassDrawable.Variant.STANDARD, tokens.cornerRadiusSmPx, false));
        drawerSearchBox.setPadding(inset * 2, pinnedGap, inset, pinnedGap);
        LinearLayout.LayoutParams dsbLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        dsbLp.topMargin = edge;
        dsbLp.bottomMargin = edge;
        drawerSearchBox.setLayoutParams(dsbLp);
        LinearLayout.LayoutParams dsIconLp = new LinearLayout.LayoutParams(sIconSize, sIconSize);
        dsIconLp.setMarginEnd(edge);
        drawerSearchIcon.setLayoutParams(dsIconLp);
        drawerSearchIcon.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.SEARCH, tokens.textSecondary));
        drawerSearchInput.setTextColor(tokens.textPrimary);
        drawerSearchInput.setHintTextColor(tokens.textSecondary);
        drawerSearchInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
        drawerSearchInput.setMinimumHeight(touch - tokens.dp(4f));
        drawerSearchClearBtn.setLayoutParams(new LinearLayout.LayoutParams(clearSize, clearSize));
        drawerSearchClearBtn.setBackgroundColor(Color.TRANSPARENT);
        drawerSearchClearBtn.setPadding(inset, inset, inset, inset);
        drawerSearchClearBtn.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.CLOSE, tokens.textSecondary));
        updateFilterButtons();

        // Quick Controls Sheet
        int cardPadLg = Math.round(tokens.portalRadiusPx);
        quickOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        quickCard.setBackground(new MiOSGlassLayerDrawable(
                quickCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        quickCard.setPadding(cardPadLg, gap, cardPadLg, gap);
        quickTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsBrandSp);
        quickTitle.setTextColor(tokens.textPrimary);
        stylePill(quickDoneBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary);
        quickSummary.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        quickSummary.setTextColor(tokens.textSecondary);
        quickSummary.setPadding(0, edge, 0, edge);
        quickThemeLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        quickThemeLabel.setTextColor(tokens.textSecondary);
        quickThemeLabel.setPadding(0, pinnedGap * 2, 0, pinnedGap * 2);
        quickGlassLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        quickGlassLabel.setTextColor(tokens.textSecondary);
        quickGlassLabel.setPadding(0, edge, 0, edge);
        updateQuickControlState();

        stylePillWithTopMargin(quickTerminalBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary, edge);
        stylePillWithTopMargin(quickPortalBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg, edge);
        stylePillWithTopMargin(quickWallpaperBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary, edge);
        stylePillWithTopMargin(quickSysSettingsBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary, edge);

        // App Action Sheet
        actionOverlay.setBackgroundColor(MiOSGlassGeometry.scaleAlpha(tokens.glassScrim, scrimAlpha));
        actionCard.setBackground(new MiOSGlassLayerDrawable(
                actionCard, root, tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, this));
        actionCard.setPadding(cardPadLg, gap, cardPadLg, gap);
        int actIconSize = Math.round(tokens.dp(44f));
        LinearLayout.LayoutParams aiLp = new LinearLayout.LayoutParams(actIconSize, actIconSize);
        aiLp.setMarginEnd(edge + inset);
        actionIcon.setLayoutParams(aiLp);
        actionLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsLgSp);
        actionLabel.setTextColor(tokens.textPrimary);
        actionPkg.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
        actionPkg.setTextColor(tokens.textSecondary);
        stylePillWithTopMargin(actionPinHomeBtn, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg, gap);
        stylePillWithTopMargin(actionPinDockBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary, edge);
        stylePillWithTopMargin(actionInfoBtn, MiOSGlassDrawable.Variant.STANDARD, tokens.textPrimary, edge);
        stylePillWithTopMargin(actionUninstallBtn, MiOSGlassDrawable.Variant.DANGER, tokens.error, edge);
        stylePillWithTopMargin(actionCancelBtn, MiOSGlassDrawable.Variant.SUBTLE, tokens.textPrimary, edge);

        applyOverlayInsets();
    }

    @SuppressWarnings("deprecation")
    private void setupInsets() {
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            boolean keyboardOpen;
            int oldInsetLeft = insetLeft, oldInsetRight = insetRight;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                android.graphics.Insets sys = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                android.graphics.Insets ime = insets.getInsets(WindowInsets.Type.ime());
                insetTop = sys.top;
                insetLeft = sys.left;
                insetRight = sys.right;
                keyboardOpen = ime.bottom > sys.bottom;
                insetBottom = Math.max(sys.bottom, ime.bottom);
                android.view.DisplayCutout cut = insets.getDisplayCutout();
                int cw = 0;
                int cb = 0;
                if (cut != null) {
                    for (android.graphics.Rect rc : cut.getBoundingRects()) {
                        if (rc.top <= 0) {
                            cw = Math.max(cw, rc.width());
                            cb = Math.max(cb, rc.bottom);
                        }
                    }
                }
                if (cw != cutoutWidthPx || cb != cutoutBottomPx) {
                    cutoutWidthPx = cw;
                    cutoutBottomPx = cb;
                    uiHandler.post(this::applyThemeAndGlass);
                }
                // The island replaces the status bar: it sits in the cutout row, not below it.
                insetTop = 0;
            } else {
                insetTop = insets.getSystemWindowInsetTop();
                insetLeft = insets.getSystemWindowInsetLeft();
                insetRight = insets.getSystemWindowInsetRight();
                insetBottom = insets.getSystemWindowInsetBottom();
                keyboardOpen = insetBottom > tokens.dp(120f);
            }
            mainColumn.setPadding(insetLeft, insetTop, insetRight, insetBottom);
            if (portalPanel != null) portalPanel.setSafeInsets(
                    insetLeft, Math.max(insetTop, cutoutBottomPx), insetRight, insetBottom);
            if (keyboardOpen != imeVisible) {
                imeVisible = keyboardOpen;
                bottomDockWrap.setVisibility(imeVisible ? View.GONE : View.VISIBLE);
            }
            applyOverlayInsets();
            if (oldInsetLeft != insetLeft || oldInsetRight != insetRight) rebuildDockPinnedApps();
            scheduleBackdropCapture(16);
            return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    ? WindowInsets.CONSUMED
                    : insets.consumeSystemWindowInsets();
        });
    }

    private void applyOverlayInsets() {
        int marginX = Math.max(tokens.gapPx, Math.round(tokens.edgeMarginPx + tokens.insetPx));
        int topPad = Math.max(tokens.gapPx, Math.round(tokens.edgeMarginPx + tokens.insetPx));
        int dockOffset = imeVisible ? 0 : (tokens.dockHeightPx + Math.round(tokens.edgeMarginPx + tokens.panelPinnedGapPx));
        int bottomPad = insetBottom + dockOffset + Math.round(tokens.edgeMarginPx);

        for (FrameLayout overlay : new FrameLayout[]{quickOverlay, actionOverlay}) {
            if (overlay != null) {
                overlay.setPadding(insetLeft + marginX, insetTop + topPad, insetRight + marginX, bottomPad);
            }
        }
        if (drawerOverlay != null) {
            // The expanded dock ([desktop.dock]): grows UPWARD from the bar at the bar's width, to
            // expand_height_fraction of the output, clamped to [expand_min_height_px, expand_max_height_px].
            int screenH = root != null && root.getHeight() > 0 ? root.getHeight()
                    : getResources().getDisplayMetrics().heightPixels;
            int screenW = root != null && root.getWidth() > 0 ? root.getWidth()
                    : getResources().getDisplayMetrics().widthPixels;
            int barGap = Math.round(tokens.panelPinnedGapPx);
            int drawerBottom = insetBottom + (imeVisible ? 0 : tokens.dockHeightPx + Math.round(tokens.edgeMarginPx))
                    + Math.round(tokens.edgeMarginPx) + barGap;
            int want = Math.round(screenH * 0.62f);
            int expanded = Math.max(Math.round(tokens.dp(260f)), Math.min(Math.round(tokens.dp(760f)), want));
            int top = Math.max(insetTop + topPad, screenH - drawerBottom - expanded);
            int barW = bottomDock != null ? bottomDock.getWidth() : 0;
            int minW = Math.round(tokens.dp(300f));
            int side = insetLeft + marginX;
            if (barW >= minW && barW < screenW - side * 2) {
                side = (screenW - barW) / 2;
            }
            drawerOverlay.setPadding(side, top, side, drawerBottom);
        }
    }

    private void reloadCatalogAndViews() {
        catalogRefreshPending = true;
        if (!resumed || !firstFrameDrawn || catalogLoading || isDestroyed()) return;
        catalogRefreshPending = false;
        catalogLoading = true;
        LauncherAppEntry portal = new LauncherAppEntry(
                LauncherModel.PORTAL_PACKAGE, LauncherModel.PORTAL_MAIN_CLASS,
                getString(R.string.launcher_hero_portal), true, true);
        catalogExecutor.execute(() -> {
            List<LauncherAppEntry> entries = new ArrayList<>();
            entries.add(portal);
            List<LauncherActivityInfo> infos = java.util.Collections.emptyList();
            boolean succeeded = false;
            if (launcherApps != null) {
                try {
                    infos = launcherApps.getActivityList(null, Process.myUserHandle());
                    for (LauncherActivityInfo info : infos) {
                        if (info.getComponentName() == null) continue;
                        String pkg = info.getComponentName().getPackageName();
                        String cls = info.getComponentName().getClassName();
                        if (LauncherModel.LAUNCHER_COMPONENT.equals(LauncherAppEntry.makeKey(pkg, cls))
                                || (getPackageName().equals(pkg) && LauncherModel.PORTAL_BROWSER_ALIAS.equals(cls))) continue;
                        CharSequence displayLabel = info.getLabel();
                        ApplicationInfo ai = info.getApplicationInfo();
                        boolean isSystem = ai != null && ((ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0
                                || (ai.flags & ApplicationInfo.FLAG_UPDATED_SYSTEM_APP) != 0);
                        entries.add(new LauncherAppEntry(pkg, cls,
                                displayLabel == null ? pkg : displayLabel.toString(),
                                isSystem || LauncherModel.isMiosPackage(pkg), false));
                    }
                    succeeded = true;
                } catch (RuntimeException ignored) {
                    // Keep launcher/dock usable; never seed pins from an incomplete result.
                }
            }
            List<LauncherActivityInfo> resolvedInfos = infos;
            boolean scanSucceeded = succeeded;
            uiHandler.post(() -> {
                catalogLoading = false;
                if (isDestroyed()) return;
                if (!resumed) {
                    catalogRefreshPending = true;
                    return;
                }
                if (scanSucceeded) {
                    icons.primeCatalog(resolvedInfos);
                    applyLauncherCatalog(entries);
                }
                if (catalogRefreshPending) reloadCatalogAndViews();
            });
        });
    }

    private void applyLauncherCatalog(List<LauncherAppEntry> entries) {
        catalog.clear();
        catalog.addAll(entries);
        homePinnedKeys.clear();
        if (prefs.isHomePinsSeeded()) {
            homePinnedKeys.addAll(prefs.getHomePinnedKeys());
        } else {
            homePinnedKeys.addAll(LauncherModel.seedHomePins(catalog, LauncherModel.DEFAULT_HOME_SEED_COUNT));
            prefs.setHomePinnedKeys(homePinnedKeys);
        }

        dockPinnedKeys.clear();
        List<String> savedDock = prefs.getDockPinnedKeys();
        desktopDock = !prefs.hasCustomDockPins()
                && LauncherModel.usesDesktopDock(prefs.isDockPinsSeeded(), savedDock, catalog);
        if (!desktopDock) dockPinnedKeys.addAll(savedDock);

        rebuildAllAppViews();
        refreshHeroCards();
    }

    private void rebuildAllAppViews() {
        rebuildFavoritesGrid();
        rebuildDockPinnedApps();
        if (drawerOverlay.getVisibility() == View.VISIBLE) {
            rebuildDrawerGrid();
        }
        String q = homeSearchInput.getText() == null ? "" : homeSearchInput.getText().toString();
        if (!q.trim().isEmpty()) {
            rebuildInlineSearchResults(q);
        }
    }

    private void rebuildFavoritesGrid() {
        favoritesGrid.removeAllViews();
        List<LauncherAppEntry> pinned = LauncherModel.resolveEntries(homePinnedKeys, catalog);
        if (pinned.isEmpty()) {
            TextView empty = new TextView(this);
            empty.setText(R.string.launcher_favorites_empty);
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            empty.setTextColor(tokens.textSecondary);
            empty.setGravity(Gravity.CENTER);
            empty.setPadding(tokens.gapPx, tokens.gapPx, tokens.gapPx, tokens.gapPx);
            favoritesGrid.addView(empty);
            return;
        }
        int cols = LauncherModel.gridColumnsForOrientation(isLandscape());
        populateAppGrid(favoritesGrid, pinned, cols);
    }

    private void rebuildDrawerGrid() {
        String q = drawerSearchInput.getText() == null ? "" : drawerSearchInput.getText().toString();
        Set<String> pinSet = new HashSet<>(homePinnedKeys);
        List<LauncherAppEntry> filtered = LauncherModel.filterAndRank(catalog, q, drawerFilter, pinSet);
        drawerTitle.setText(getString(R.string.launcher_drawer_title) + " (" + filtered.size() + ")");
        drawerGrid.removeAllViews();
        if (filtered.isEmpty()) {
            TextView empty = new TextView(this);
            empty.setText(R.string.launcher_search_empty);
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
            empty.setTextColor(tokens.textSecondary);
            empty.setGravity(Gravity.CENTER);
            empty.setPadding(tokens.gapPx, tokens.gapPx * 2, tokens.gapPx, tokens.gapPx * 2);
            drawerGrid.addView(empty);
            return;
        }
        int cols = LauncherModel.gridColumnsForOrientation(isLandscape());
        populateAppGrid(drawerGrid, filtered, cols);
    }

    private void populateAppGrid(LinearLayout container, List<LauncherAppEntry> entries, int cols) {
        int tilePlate = Math.max(tokens.dp(50f), Math.min(tokens.dp(60f), tokens.appTilePx));
        int iconSize = Math.max(tokens.dp(32f), Math.min(tokens.dp(38f), tokens.appIconSizePx));
        int cellPadV = Math.round(tokens.edgeMarginPx);
        int cellPadH = Math.round(tokens.panelPinnedGapPx * 2);
        Drawable fallback = LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.textSecondary);

        for (int i = 0; i < entries.size(); i += cols) {
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            for (int c = 0; c < cols; c++) {
                int idx = i + c;
                if (idx >= entries.size()) {
                    View spacer = new View(this);
                    row.addView(spacer, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
                    continue;
                }
                final LauncherAppEntry entry = entries.get(idx);
                LinearLayout cell = new LinearLayout(this);
                cell.setOrientation(LinearLayout.VERTICAL);
                cell.setGravity(Gravity.CENTER_HORIZONTAL);
                cell.setPadding(cellPadH, cellPadV, cellPadH, cellPadV);
                cell.setClickable(true);
                cell.setFocusable(true);
                cell.setContentDescription(entry.label);
                cell.setOnClickListener(v -> launchEntry(entry));
                cell.setOnLongClickListener(v -> {
                    showActionSheet(entry);
                    return true;
                });

                FrameLayout plate = new FrameLayout(this);
                plate.setBackground(new MiOSGlassDrawable(
                        tokens, MiOSGlassDrawable.Variant.SUBTLE, tokens.dp(18f), false));
                int platePad = Math.max(tokens.dp(6f), (tilePlate - iconSize) / 2);
                plate.setPadding(platePad, platePad, platePad, platePad);

                ImageView iconView = new ImageView(this);
                iconView.setScaleType(ImageView.ScaleType.FIT_CENTER);
                icons.bindIcon(iconView, entry, fallback);
                plate.addView(iconView, matchParent());

                TextView label = new TextView(this);
                label.setText(entry.label);
                label.setSingleLine(true);
                label.setEllipsize(TextUtils.TruncateAt.END);
                label.setGravity(Gravity.CENTER);
                label.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
                label.setTextColor(tokens.textPrimary);
                label.setPadding(0, Math.round(tokens.insetPx), 0, 0);

                cell.addView(plate, new LinearLayout.LayoutParams(tilePlate, tilePlate));
                cell.addView(label, new LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
                row.addView(cell, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
            }
            container.addView(row, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        }
    }

    /** Desktop default pin order, or the operator's explicit Android pin choices. */
    private void rebuildDockPinnedApps() {
        dockRow.removeAllViews();
        List<View> items = new ArrayList<>();
        items.add(dockDrawerBtn);
        List<LauncherAppEntry> pinned = LauncherModel.resolveEntries(dockPinnedKeys, catalog);
        if (desktopDock) {
            String[] configured = getResources().getStringArray(R.array.mios_launcher_desktop_dock);
            for (LauncherModel.DesktopDockAction action : LauncherModel.desktopDockActions(configured)) {
                items.add(desktopDockTile(action));
            }
        } else {
            for (LauncherAppEntry entry : pinned) {
                if (entry.isSynthetic) continue;
                ImageButton button = makeIconButton(entry.label, v -> launchEntry(entry));
                button.setOnLongClickListener(v -> { showActionSheet(entry); return true; });
                icons.bindIcon(button, entry, LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.textSecondary));
                items.add(button);
            }
            items.add(dockPortalBtn);
        }
        int inset = Math.round(tokens.insetPx);
        int available = getResources().getDisplayMetrics().widthPixels
                - insetLeft - insetRight - 2 * Math.round(tokens.edgeMarginPx) - 4 * inset;
        int preferredGap = Math.round(tokens.edgeMarginPx); // desktop Glass.gap, not the web Portal gutter
        int gap = LauncherModel.dockGap(available, items.size(), preferredGap, tokens.touchTargetPx);
        int size = LauncherModel.dockTileWidth(available, items.size(), tokens.dockHeightPx - preferredGap, gap);
        int pad = Math.max(0, (size - tokens.appIconSizePx) / 2);
        for (int i = 0; i < items.size(); i++) {
            View tile = items.get(i);
            if (tile != dockDrawerBtn) tile.setBackground(null);
            tile.setPadding(pad, pad, pad, pad);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(size,
                    Math.min(tokens.dockHeightPx, Math.max(size, tokens.touchTargetPx)));
            if (i > 0) lp.setMarginStart(gap);
            dockRow.addView(tile, lp);
        }
    }

    private View desktopDockTile(LauncherModel.DesktopDockAction action) {
        return switch (action) {
            case TERMINAL -> dockTile(R.string.launcher_desktop_terminal, LauncherIcons.Glyph.TERMINAL,
                    v -> launchPackageOrToast(LauncherModel.TERMINAL_PACKAGE));
            case PORTAL -> dockPortalBtn;
            case AI -> dockTile(R.string.launcher_desktop_ai, LauncherIcons.Glyph.AI,
                    v -> openUrlInPortal(Uri.parse(prefs.getPortalHomeUrl()).buildUpon()
                            .fragment("/chat").build().toString()));
            case FILES -> dockTile(R.string.launcher_desktop_files, LauncherIcons.Glyph.FILES,
                    v -> launchFiles());
            case SOFTWARE -> dockTile(R.string.launcher_desktop_software, LauncherIcons.Glyph.SOFTWARE,
                    v -> openAndroidSettings(Settings.ACTION_MANAGE_APPLICATIONS_SETTINGS));
        };
    }

    private ImageButton dockTile(int label, LauncherIcons.Glyph glyph, View.OnClickListener listener) {
        ImageButton button = makeIconButton(getString(label), listener);
        button.setImageDrawable(LauncherIcons.glyph(glyph, tokens.textPrimary));
        return button;
    }

    private int showStatus(int flag) {
        return getResources().getBoolean(flag) ? View.VISIBLE : View.GONE;
    }

    private void rebuildInlineSearchResults(String rawQuery) {
        searchResultsCard.removeAllViews();
        String trimmed = rawQuery == null ? "" : rawQuery.trim();
        if (trimmed.isEmpty()) {
            searchResultsCard.setVisibility(View.GONE);
            return;
        }
        searchResultsCard.setVisibility(View.VISIBLE);
        int inset = Math.round(tokens.insetPx);
        int edge = Math.round(tokens.edgeMarginPx);

        String directUrl = LauncherModel.detectDirectHttpsUrl(trimmed);
        if (directUrl != null) {
            TextView urlRow = makePillButton(
                    getString(R.string.launcher_search_open_url) + " · " + directUrl.replaceFirst("^https://", ""),
                    v -> openUrlInPortal(directUrl));
            urlRow.setEllipsize(TextUtils.TruncateAt.MIDDLE);
            stylePill(urlRow, MiOSGlassDrawable.Variant.PRIMARY, tokens.primaryFg);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            lp.bottomMargin = edge;
            searchResultsCard.addView(urlRow, lp);
        }

        List<LauncherAppEntry> matches = LauncherModel.filterAndRank(
                catalog, trimmed, LauncherModel.FilterMode.ALL, null);
        if (matches.isEmpty() && directUrl == null) {
            TextView empty = new TextView(this);
            empty.setText(R.string.launcher_search_empty);
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
            empty.setTextColor(tokens.textSecondary);
            empty.setPadding(edge, edge, edge, edge);
            searchResultsCard.addView(empty);
            return;
        }
        int shown = Math.min(6, matches.size());
        Drawable fallback = LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.textSecondary);
        int iconSize = Math.round(tokens.dp(32f));
        for (int i = 0; i < shown; i++) {
            final LauncherAppEntry entry = matches.get(i);
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(Gravity.CENTER_VERTICAL);
            row.setMinimumHeight(tokens.touchTargetPx);
            row.setPadding(edge, inset, edge, inset);
            row.setBackground(new MiOSGlassDrawable(
                    tokens, MiOSGlassDrawable.Variant.SUBTLE, tokens.cornerRadiusSmPx, false));
            row.setOnClickListener(v -> {
                homeSearchInput.setText("");
                hideKeyboard(homeSearchInput);
                launchEntry(entry);
            });
            row.setOnLongClickListener(v -> {
                showActionSheet(entry);
                return true;
            });

            ImageView iv = new ImageView(this);
            iv.setScaleType(ImageView.ScaleType.FIT_CENTER);
            LinearLayout.LayoutParams ilp = new LinearLayout.LayoutParams(iconSize, iconSize);
            ilp.setMarginEnd(edge + inset);
            icons.bindIcon(iv, entry, fallback);

            LinearLayout meta = new LinearLayout(this);
            meta.setOrientation(LinearLayout.VERTICAL);
            TextView name = new TextView(this);
            name.setText(entry.label);
            name.setSingleLine(true);
            name.setTypeface(Typeface.DEFAULT_BOLD);
            name.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsMdSp);
            name.setTextColor(tokens.textPrimary);
            TextView pkg = new TextView(this);
            pkg.setText(entry.packageName);
            pkg.setSingleLine(true);
            pkg.setEllipsize(TextUtils.TruncateAt.MIDDLE);
            pkg.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsXsSp);
            pkg.setTextColor(tokens.textSecondary);
            meta.addView(name);
            meta.addView(pkg);

            row.addView(iv, ilp);
            row.addView(meta, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
            LinearLayout.LayoutParams rlp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            if (i > 0) rlp.topMargin = inset;
            searchResultsCard.addView(row, rlp);
        }
    }

    private void submitHomeSearch() {
        String raw = homeSearchInput.getText() == null ? "" : homeSearchInput.getText().toString().trim();
        if (raw.isEmpty()) return;
        String directUrl = LauncherModel.detectDirectHttpsUrl(raw);
        if (directUrl != null) {
            homeSearchInput.setText("");
            hideKeyboard(homeSearchInput);
            openUrlInPortal(directUrl);
            return;
        }
        if (raw.regionMatches(true, 0, "http://", 0, 7)) {
            Toast.makeText(this, R.string.error_cleartext_title, Toast.LENGTH_SHORT).show();
            openUrlInPortal(raw);
            return;
        }
        List<LauncherAppEntry> matches = LauncherModel.filterAndRank(
                catalog, raw, LauncherModel.FilterMode.ALL, null);
        if (!matches.isEmpty()) {
            homeSearchInput.setText("");
            hideKeyboard(homeSearchInput);
            launchEntry(matches.get(0));
        }
    }

    private void refreshHeroCards() {
        heroPortalIcon.setImageDrawable(LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.accent));
        styleBadge(heroPortalBadge, getString(R.string.launcher_hero_portal_sub), tokens.accent);

        boolean vmInstalled = isPackageInstalled(LauncherModel.TERMINAL_PACKAGE);
        heroVmIcon.setImageDrawable(LauncherIcons.glyph(
                LauncherIcons.Glyph.TERMINAL, vmInstalled ? tokens.textPrimary : tokens.textSecondary));
        styleBadge(heroVmBadge,
                getString(vmInstalled ? R.string.launcher_badge_installed : R.string.launcher_badge_missing),
                vmInstalled ? tokens.ok : tokens.textSecondary);

        boolean tsInstalled = isPackageInstalled(LauncherModel.TAILSCALE_PACKAGE);
        // Android reports VPN transport even when another app owns the tunnel.
        // An installed client is the only Tailscale-specific state we can assert here.
        heroTailscaleIcon.setImageDrawable(LauncherIcons.glyph(
                LauncherIcons.Glyph.TAILSCALE, tsInstalled ? tokens.info : tokens.textSecondary));
        styleBadge(heroTailscaleBadge, getString(tsInstalled ? R.string.launcher_badge_installed
                : R.string.launcher_badge_missing), tsInstalled ? tokens.info : tokens.textSecondary);
    }

    private void styleBadge(TextView badge, String text, int color) {
        badge.setText(text);
        badge.setTextColor(color);
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(MiOSGlassGeometry.withAlpha(color, tokens.isDark ? 0.16f : 0.12f));
        bg.setStroke(Math.max(1, Math.round(tokens.hairlinePx)), MiOSGlassGeometry.withAlpha(color, 0.36f));
        bg.setCornerRadius(tokens.dp(99f));
        badge.setBackground(bg);
    }

    private void networkAvailable() {
        if (!resumed) return;
        refreshNetworkState();
        if (portalPanel != null) portalPanel.onNetworkAvailable();
    }

    private void refreshNetworkState() {
        boolean vpn = false;
        boolean wifi = false;
        boolean cell = false;
        if (connectivityManager != null) {
            try {
                Network active = connectivityManager.getActiveNetwork();
                if (active != null) {
                    NetworkCapabilities caps = connectivityManager.getNetworkCapabilities(active);
                    if (caps != null) {
                        vpn = caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN);
                        wifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI);
                        cell = caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR);
                    }
                }
                if (!vpn) {
                    @SuppressWarnings("deprecation")
                    Network[] all = connectivityManager.getAllNetworks();
                    for (Network net : all) {
                        NetworkCapabilities caps = connectivityManager.getNetworkCapabilities(net);
                        if (caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
                            vpn = true;
                            break;
                        }
                    }
                }
            } catch (RuntimeException ignored) {
                // Keep safe defaults.
            }
        }
        boolean vpnChanged = (vpn != vpnActive);
        vpnActive = vpn;
        wifiConnected = wifi;
        cellConnected = cell;
        refreshHeaderPill();
        if (vpnChanged) {
            refreshHeroCards();
        }
    }

    private void refreshHeaderPill() {
        Date now = new Date();
        String clockFormat = getResources().getBoolean(R.bool.mios_launcher_clock_24h) ? "HH:mm" : "h:mm";
        if (getResources().getBoolean(R.bool.mios_launcher_show_seconds)) clockFormat += ":ss";
        if (!getResources().getBoolean(R.bool.mios_launcher_clock_24h)) clockFormat += " a";
        headerClockText.setText(new SimpleDateFormat(clockFormat, Locale.getDefault()).format(now));
        headerTitleText.setText(new SimpleDateFormat(getString(R.string.mios_launcher_date_format),
                Locale.getDefault()).format(now));
        if (batteryPct < 0) {
            Intent sticky = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
            readBattery(sticky);
        }
        if (batteryPct >= 0) {
            int batteryColor = batteryCharging ? tokens.ok : tokens.textPrimary;
            int iconSize = Math.max(1, tokens.topHeightPx - 2 * Math.round(tokens.insetPx));
            Drawable battery = LauncherIcons.battery(batteryPct, batteryCharging, batteryColor);
            battery.setBounds(0, 0, iconSize, iconSize);
            headerBatteryText.setCompoundDrawablesRelative(battery, null, null, null);
            headerBatteryText.setCompoundDrawablePadding(Math.round(tokens.insetPx) / 2);
            headerBatteryText.setText(batteryPct + "%");
            headerBatteryText.setContentDescription(getString(batteryCharging
                    ? R.string.launcher_status_battery_charging : R.string.launcher_status_battery, batteryPct));
            headerBatteryText.setTextColor(batteryColor);
        } else {
            headerBatteryText.setText(null);
            headerBatteryText.setCompoundDrawablesRelative(null, null, null, null);
            headerBatteryText.setContentDescription(null);
        }

        int netColor;
        String netLabel;
        LauncherIcons.Glyph netGlyph;
        if (vpnActive) {
            netColor = tokens.ok;
            netLabel = getString(R.string.launcher_status_vpn);
            netGlyph = LauncherIcons.Glyph.VPN_SHIELD;
        } else if (wifiConnected || cellConnected) {
            netColor = tokens.info;
            netLabel = getString(wifiConnected ? R.string.launcher_status_wifi : R.string.launcher_status_cell);
            netGlyph = wifiConnected ? LauncherIcons.Glyph.WIFI : LauncherIcons.Glyph.CELL;
        } else {
            netColor = tokens.textSecondary;
            netLabel = getString(R.string.launcher_status_offline);
            netGlyph = LauncherIcons.Glyph.OFFLINE;
        }
        headerNetIcon.setImageDrawable(LauncherIcons.glyph(netGlyph, netColor));
        headerNetIcon.setContentDescription(netLabel);
        headerPillWrap.post(this::balanceIslandHalves);

        if (quickOverlay.getVisibility() == View.VISIBLE) {
            updateQuickControlState();
        }
    }

    private void refreshDefaultHomeBanner() {
        if (defaultHomeBanner == null) return;
        defaultHomeBanner.setVisibility(isMiOSDefaultHome() ? View.GONE : View.VISIBLE);
    }

    private boolean handleHomeSwipeGesture(MotionEvent event) {
        if (anyOverlayVisible()) return false;
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                swipeStartX = event.getRawX();
                swipeStartY = event.getRawY();
                swipeTracking = true;
                break;
            case MotionEvent.ACTION_UP:
                if (swipeTracking) {
                    swipeTracking = false;
                    float dx = event.getRawX() - swipeStartX;
                    float dy = event.getRawY() - swipeStartY;
                    if (dy < -tokens.dp(64f) && Math.abs(dy) > Math.abs(dx) * 1.6f
                            && !homeScroll.canScrollVertically(1)) {
                        showDrawer();
                        return true;
                    }
                }
                break;
            case MotionEvent.ACTION_CANCEL:
                swipeTracking = false;
                break;
            default:
                break;
        }
        return false;
    }

    private void showDrawer() {
        closeLauncherPortal();
        hideQuickControls();
        hideActionSheet();
        captureBackdropNow();
        rebuildDrawerGrid();
        applyOverlayInsets();
        setHomeContentShown(false);
        showOverlayAnimated(drawerOverlay, drawerCard);
        updateDrawerGlowState();
        updateDrawerGlowSchedule();
    }

    /** The expanded dock replaces the home surface: fade the home content so nothing shows through its glass. */
    private void setHomeContentShown(boolean shown) {
        float target = shown ? 1f : 0f;
        for (View v : new View[]{headerPillWrap, homeScroll}) {
            if (v == null) continue;
            v.animate().cancel();
            v.animate().alpha(target).setDuration(Math.max(1, tokens.panelTransitionMs)).start();
        }
    }

    private void hideDrawer() {
        hideKeyboard(drawerSearchInput);
        drawerSearchInput.clearFocus();
        hideOverlay(drawerOverlay, drawerCard);
        setHomeContentShown(true);
        updateDrawerGlowState();
        updateDrawerGlowSchedule();
    }

    private void updateDrawerGlowState() {
        if (drawerGlowDrawable != null) {
            boolean expanded = drawerOverlay != null && drawerOverlay.getVisibility() == View.VISIBLE;
            drawerGlowDrawable.setActive(expanded);
            if (dockDrawerBtn != null) dockDrawerBtn.setBackground(expanded ? drawerGlowDrawable : null);
        }
    }

    private void setDrawerFilter(LauncherModel.FilterMode mode) {
        drawerFilter = mode;
        updateFilterButtons();
        rebuildDrawerGrid();
    }

    private void updateFilterButtons() {
        stylePill(filterAllBtn, drawerFilter == LauncherModel.FilterMode.ALL
                        ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                drawerFilter == LauncherModel.FilterMode.ALL ? tokens.primaryFg : tokens.textPrimary);
        stylePill(filterPinnedBtn, drawerFilter == LauncherModel.FilterMode.PINNED
                        ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                drawerFilter == LauncherModel.FilterMode.PINNED ? tokens.primaryFg : tokens.textPrimary);
        stylePill(filterSystemBtn, drawerFilter == LauncherModel.FilterMode.MIOS_AND_SYSTEM
                        ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                drawerFilter == LauncherModel.FilterMode.MIOS_AND_SYSTEM ? tokens.primaryFg : tokens.textPrimary);
        filterAllBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        filterPinnedBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
        filterSystemBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, tokens.fsSmSp);
    }

    private void showQuickControls() {
        hideDrawer();
        hideActionSheet();
        captureBackdropNow();
        updateQuickControlState();
        showOverlayAnimated(quickOverlay, quickCard);
    }

    private void hideQuickControls() {
        hideOverlay(quickOverlay, quickCard);
    }

    private void updateQuickControlState() {
        boolean isDefault = isMiOSDefaultHome();
        String netLabel = vpnActive ? getString(R.string.launcher_status_vpn)
                : ((wifiConnected || cellConnected) ? getString(R.string.launcher_mesh_standby)
                : getString(R.string.launcher_mesh_offline));
        quickSummary.setText(netLabel + " · "
                + getString(isDefault ? R.string.launcher_already_default_home : R.string.launcher_set_default_home));

        PortalPreferences.ThemeMode current = prefs.getThemeMode();
        stylePill(quickThemeSystemBtn, current == PortalPreferences.ThemeMode.SYSTEM
                        ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                current == PortalPreferences.ThemeMode.SYSTEM ? tokens.primaryFg : tokens.textPrimary);
        stylePill(quickThemeLightBtn, current == PortalPreferences.ThemeMode.LIGHT
                        ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                current == PortalPreferences.ThemeMode.LIGHT ? tokens.primaryFg : tokens.textPrimary);
        stylePill(quickThemeDarkBtn, current == PortalPreferences.ThemeMode.DARK
                        ? MiOSGlassDrawable.Variant.PRIMARY : MiOSGlassDrawable.Variant.STANDARD,
                current == PortalPreferences.ThemeMode.DARK ? tokens.primaryFg : tokens.textPrimary);

        quickReducedSwitch.setChecked(prefs.isReducedTransparency());
        quickDefaultHomeBtn.setText(isDefault
                ? R.string.launcher_already_default_home : R.string.launcher_set_default_home);
        stylePillWithTopMargin(quickDefaultHomeBtn,
                isDefault ? MiOSGlassDrawable.Variant.ACTIVE_TAB : MiOSGlassDrawable.Variant.PRIMARY,
                isDefault ? tokens.textPrimary : tokens.primaryFg, Math.round(tokens.edgeMarginPx));
    }

    private void showActionSheet(LauncherAppEntry entry) {
        if (entry == null) return;
        selectedActionEntry = entry;
        captureBackdropNow();
        actionLabel.setText(entry.label);
        actionPkg.setText(entry.packageName);
        icons.bindIcon(actionIcon, entry, LauncherIcons.glyph(LauncherIcons.Glyph.PORTAL, tokens.accent));
        actionPinHomeBtn.setText(homePinnedKeys.contains(entry.componentKey)
                ? R.string.launcher_unpin_home : R.string.launcher_pin_home);
        actionPinDockBtn.setText(dockPinnedKeys.contains(entry.componentKey)
                ? R.string.launcher_unpin_dock : R.string.launcher_pin_dock);
        boolean canUninstall = !entry.isSynthetic
                && !getPackageName().equals(entry.packageName)
                && isUserUninstallableApp(entry.packageName);
        actionUninstallBtn.setVisibility(canUninstall ? View.VISIBLE : View.GONE);
        showOverlayAnimated(actionOverlay, actionCard);
    }

    private boolean isUserUninstallableApp(String pkg) {
        try {
            ApplicationInfo ai = getPackageManager().getApplicationInfo(pkg, 0);
            return (ai.flags & ApplicationInfo.FLAG_SYSTEM) == 0;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private void hideActionSheet() {
        hideOverlay(actionOverlay, actionCard);
    }

    private void togglePinHomeSelected() {
        if (selectedActionEntry == null) return;
        LauncherModel.PinResult res = LauncherModel.togglePin(
                homePinnedKeys, selectedActionEntry.componentKey, LauncherModel.MAX_HOME_PINNED);
        if (res == LauncherModel.PinResult.LIMIT_REACHED) {
            Toast.makeText(this, R.string.launcher_home_full, Toast.LENGTH_SHORT).show();
        } else if (res == LauncherModel.PinResult.ADDED || res == LauncherModel.PinResult.REMOVED) {
            prefs.setHomePinnedKeys(homePinnedKeys);
            rebuildAllAppViews();
        }
        hideActionSheet();
    }

    private void togglePinDockSelected() {
        if (selectedActionEntry == null) return;
        LauncherModel.PinResult res = LauncherModel.togglePin(
                dockPinnedKeys, selectedActionEntry.componentKey, LauncherModel.MAX_DOCK_PINNED);
        if (res == LauncherModel.PinResult.LIMIT_REACHED) {
            Toast.makeText(this, R.string.launcher_dock_full, Toast.LENGTH_SHORT).show();
        } else if (res == LauncherModel.PinResult.ADDED || res == LauncherModel.PinResult.REMOVED) {
            desktopDock = false;
            prefs.setDockPinnedKeys(dockPinnedKeys);
            rebuildDockPinnedApps();
        }
        hideActionSheet();
    }

    private void openSelectedAppInfo() {
        if (selectedActionEntry == null) return;
        String pkg = selectedActionEntry.packageName;
        hideActionSheet();
        Intent info = new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS);
        info.setData(Uri.fromParts("package", pkg, null));
        info.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            startActivity(info);
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private void uninstallSelectedApp() {
        if (selectedActionEntry == null) return;
        String pkg = selectedActionEntry.packageName;
        if (selectedActionEntry.isSynthetic || getPackageName().equals(pkg) || !isUserUninstallableApp(pkg)) {
            hideActionSheet();
            return;
        }
        hideActionSheet();
        Intent delete = new Intent(Intent.ACTION_DELETE, Uri.fromParts("package", pkg, null));
        delete.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            startActivity(delete);
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private void selectThemeMode(PortalPreferences.ThemeMode mode) {
        prefs.setThemeMode(mode);
        tokens = MiOSThemeTokens.resolve(this, mode, prefs.isReducedTransparency());
        applyThemeAndGlass();
        rebuildAllAppViews();
        refreshHeaderPill();
        refreshDefaultHomeBanner();
        updateDrawerGlowSchedule();
        updateLauncherWallpaperSchedule();
        scheduleBackdropCapture(0);
        syncSystemWallpaperAsync(false);
    }

    private void applyReducedTransparency(boolean reduced) {
        prefs.setReducedTransparency(reduced);
        tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), reduced);
        applyThemeAndGlass();
        rebuildAllAppViews();
        refreshHeaderPill();
        refreshDefaultHomeBanner();
        updateDrawerGlowSchedule();
        updateLauncherWallpaperSchedule();
        scheduleBackdropCapture(0);
        syncSystemWallpaperAsync(false);
    }

    /**
     * Render and sync the MiOS Aurora bitmap to Android's system wallpaper on a background thread
     * so Recents and home-gesture transitions match MiOS instead of showing a black canvas.
     */
    private void syncSystemWallpaperAsync(boolean force) {
        if (wallpaperSyncRunning || tokens == null) return;
        final MiOSThemeTokens snapshot = tokens;
        final String modeKey = (snapshot.isDark ? "dark" : "light")
                + (snapshot.reducedTransparency ? "-solid" : "-aurora");
        if (!force && modeKey.equals(prefs.getSyncedWallpaperMode())) {
            return;
        }
        final DisplayMetrics dm = getResources().getDisplayMetrics();
        final int w = Math.min(Math.max(480, dm.widthPixels), 1080);
        final float aspect = dm.widthPixels > 0 ? ((float) dm.heightPixels / (float) dm.widthPixels) : 2.16f;
        final int h = Math.min(2400, Math.max(800, Math.round(w * aspect)));
        final Context appCtx = getApplicationContext();
        wallpaperSyncRunning = true;
        Thread worker = new Thread(() -> {
            Bitmap bmp = null;
            boolean ok = false;
            try {
                bmp = MiOSBackdropView.renderAuroraBitmap(snapshot, w, h);
                WallpaperManager wm = WallpaperManager.getInstance(appCtx);
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    wm.setBitmap(bmp, null, true, WallpaperManager.FLAG_SYSTEM);
                } else {
                    wm.setBitmap(bmp);
                }
                prefs.setSyncedWallpaperMode(modeKey);
                ok = true;
            } catch (Exception ignored) {
                // Wallpaper policy may block changes in work profiles or locked states.
            } finally {
                if (bmp != null && !bmp.isRecycled()) {
                    bmp.recycle();
                }
                wallpaperSyncRunning = false;
            }
            if (ok && force) {
                uiHandler.post(() -> {
                    if (!isDestroyed() && !isFinishing()) {
                        Toast.makeText(HomeLauncherActivity.this,
                                R.string.launcher_wallpaper_updated, Toast.LENGTH_SHORT).show();
                    }
                });
            }
        }, "mios-wallpaper-sync");
        worker.setPriority(Thread.MIN_PRIORITY + 1);
        worker.start();
    }

    private boolean anyOverlayVisible() {
        return (drawerOverlay != null && drawerOverlay.getVisibility() == View.VISIBLE)
                || (quickOverlay != null && quickOverlay.getVisibility() == View.VISIBLE)
                || (actionOverlay != null && actionOverlay.getVisibility() == View.VISIBLE);
    }

    private void showOverlayAnimated(FrameLayout overlay, View card) {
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

    private void hideOverlay(FrameLayout overlay, View card) {
        card.animate().cancel();
        overlay.setVisibility(View.GONE);
        applyWindowBlur(anyOverlayVisible());
    }

    private void applyWindowBlur(boolean open) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && getWindow() != null) {
            getWindow().setBackgroundBlurRadius(open && !tokens.reducedTransparency
                    ? Math.max(16, Math.round(tokens.shadowBlurPx)) : 0);
        }
    }

    private void launchEntry(LauncherAppEntry entry) {
        if (entry == null) return;
        if (entry.isSynthetic || LauncherModel.PORTAL_COMPONENT.equals(entry.componentKey)) {
            hideDrawer();
            launchPortalBrowser();
            return;
        }
        if (launcherApps != null) {
            try {
                launcherApps.startMainActivity(
                        new ComponentName(entry.packageName, entry.className),
                        Process.myUserHandle(), null, null);
                hideDrawer();
                return;
            } catch (ActivityNotFoundException | SecurityException ignored) {
                // Fall back to explicit component launch below.
            }
        }
        Intent intent = new Intent(Intent.ACTION_MAIN);
        intent.addCategory(Intent.CATEGORY_LAUNCHER);
        intent.setComponent(new ComponentName(entry.packageName, entry.className));
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
        try {
            startActivity(intent);
            hideDrawer();
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        if (portalPanel == null || root == null) return super.dispatchTouchEvent(event);
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) {
            portalSwipeArmed = false;
            portalSwipeClosing = portalPanel.isOpen();
            View surface = portalSwipeClosing ? portalPanel : homeScroll;
            android.graphics.Rect area = new android.graphics.Rect();
            if (!imeVisible && !anyOverlayVisible() && surface.getGlobalVisibleRect(area)
                    && area.contains((int) event.getRawX(), (int) event.getRawY())) {
                float density = tokens.density;
                portalSwipeArmed = LauncherPanelGesture.starts((event.getRawX() - area.left) / density,
                        area.width() / density, portalSwipeClosing);
                portalSwipeX = event.getRawX();
                portalSwipeY = event.getRawY();
                portalSwipeStartedAt = event.getEventTime();
            }
        } else if (action == MotionEvent.ACTION_CANCEL || action == MotionEvent.ACTION_POINTER_DOWN) {
            portalSwipeArmed = false;
        } else if (action == MotionEvent.ACTION_UP && portalSwipeArmed) {
            portalSwipeArmed = false;
            if (!imeVisible && !anyOverlayVisible() && portalSwipeClosing == portalPanel.isOpen()
                    && LauncherPanelGesture.moves((event.getRawX() - portalSwipeX) / tokens.density,
                    (event.getRawY() - portalSwipeY) / tokens.density, portalSwipeClosing,
                    event.getEventTime() - portalSwipeStartedAt)) {
                MotionEvent cancel = MotionEvent.obtain(event);
                cancel.setAction(MotionEvent.ACTION_CANCEL);
                super.dispatchTouchEvent(cancel);
                cancel.recycle();
                if (portalSwipeClosing) closeLauncherPortal();
                else launchPortalBrowser();
                return true;
            }
        }
        return super.dispatchTouchEvent(event);
    }

    private void launchPortalBrowser() {
        if (portalPanel == null || portalPanel.isOpen()) return;
        hideDrawer();
        hideQuickControls();
        hideActionSheet();
        hideKeyboard(homeSearchInput);
        homeSearchInput.clearFocus();
        portalPanel.animate().cancel();
        boolean animate = tokens.panelTransitionMs > 0
                && (Build.VERSION.SDK_INT < 26 || ValueAnimator.areAnimatorsEnabled());
        portalPanel.setTranslationX(animate ? -root.getWidth() : 0f);
        mainColumn.setVisibility(View.INVISIBLE);
        portalPanel.showPanel();
        if (animate) portalPanel.animate().translationX(0f).setDuration(tokens.panelTransitionMs).start();
    }

    private void closeLauncherPortal() {
        if (portalPanel == null || !portalPanel.isOpen()) return;
        View focused = getCurrentFocus();
        if (focused != null) {
            hideKeyboard(focused);
            focused.clearFocus();
        }
        portalPanel.animate().cancel();
        portalPanel.setTranslationX(0f);
        portalPanel.hidePanel();
        mainColumn.setVisibility(View.VISIBLE);
        if (dockPortalBtn != null && !dockPortalBtn.isInTouchMode()) dockPortalBtn.requestFocus();
    }

    private void openUrlInPortal(String url) {
        Intent view = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
        view.setClass(this, MainActivity.class);
        view.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        try {
            startActivity(view);
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private void launchPackageOrToast(String pkg) {
        Intent launch = getPackageManager().getLaunchIntentForPackage(pkg);
        if (launch == null) {
            Toast.makeText(this, R.string.launcher_app_missing, Toast.LENGTH_SHORT).show();
            return;
        }
        launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
        try {
            startActivity(launch);
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private void openNotificationSettings() {
        if (Build.VERSION.SDK_INT >= 26) {
            try {
                startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                        .putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName()));
                return;
            } catch (ActivityNotFoundException | SecurityException ignored) {
                // Some Android distributions omit the per-app settings screen.
            }
        }
        openSystemSettings();
    }

    private void launchFiles() {
        for (String packageName : new String[]{"com.google.android.documentsui", "com.android.documentsui"}) {
            Intent app = getPackageManager().getLaunchIntentForPackage(packageName);
            if (app != null) {
                try {
                    startActivity(app);
                    return;
                } catch (ActivityNotFoundException | SecurityException ignored) {
                    // Try the next installed Android file manager.
                }
            }
        }
        openAndroidSettings(android.app.DownloadManager.ACTION_VIEW_DOWNLOADS);
    }

    private void openSystemSettings() {
        openAndroidSettings(Settings.ACTION_SETTINGS);
    }

    private void openAndroidSettings(String action) {
        try {
            Intent intent = new Intent(action);
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(intent);
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private boolean isPackageInstalled(String pkg) {
        try {
            getPackageManager().getPackageInfo(pkg, 0);
            return true;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private boolean isMiOSDefaultHome() {
        Intent homeIntent = new Intent(Intent.ACTION_MAIN);
        homeIntent.addCategory(Intent.CATEGORY_HOME);
        ResolveInfo info = getPackageManager().resolveActivity(homeIntent, PackageManager.MATCH_DEFAULT_ONLY);
        return info != null && info.activityInfo != null
                && getPackageName().equals(info.activityInfo.packageName);
    }

    @SuppressWarnings("deprecation")
    private void requestDefaultHome() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            RoleManager rm = getSystemService(RoleManager.class);
            if (rm != null && rm.isRoleAvailable(RoleManager.ROLE_HOME)
                    && !rm.isRoleHeld(RoleManager.ROLE_HOME)) {
                try {
                    startActivityForResult(rm.createRequestRoleIntent(RoleManager.ROLE_HOME), REQ_ROLE_HOME);
                    return;
                } catch (ActivityNotFoundException | SecurityException ignored) {
                    // Fall through to Home settings.
                }
            }
        }
        try {
            startActivity(new Intent(Settings.ACTION_HOME_SETTINGS));
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_home_settings_unavailable, Toast.LENGTH_SHORT).show();
        }
    }

    private boolean isLandscape() {
        return getResources().getConfiguration().orientation == Configuration.ORIENTATION_LANDSCAPE;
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

    private void stylePillWithTopMargin(TextView tv, MiOSGlassDrawable.Variant variant, int textColor, int topMargin) {
        stylePill(tv, variant, textColor);
        if (tv.getLayoutParams() instanceof LinearLayout.LayoutParams) {
            LinearLayout.LayoutParams lp = (LinearLayout.LayoutParams) tv.getLayoutParams();
            lp.topMargin = topMargin;
            tv.setLayoutParams(lp);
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

    private void hideKeyboard(View target) {
        if (target == null) return;
        InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
        if (imm != null) imm.hideSoftInputFromWindow(target.getWindowToken(), 0);
    }

    private static FrameLayout.LayoutParams matchParent() {
        return new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
    }

    private static boolean containsClockOrBatteryText(View v) {
        if (v == null || v.getVisibility() != View.VISIBLE) return false;
        if (v instanceof TextView) {
            CharSequence cs = ((TextView) v).getText();
            if (cs != null) {
                String s = cs.toString().trim();
                if (s.matches(".*\\b\\d{1,2}:\\d{2}\\b.*") || s.matches(".*\\b\\d{1,3}%.*")) {
                    return true;
                }
            }
        }
        if (v instanceof ViewGroup) {
            ViewGroup vg = (ViewGroup) v;
            for (int i = 0; i < vg.getChildCount(); i++) {
                if (containsClockOrBatteryText(vg.getChildAt(i))) {
                    return true;
                }
            }
        }
        return false;
    }

    // Package-private hooks for MiOSLauncherInstrumentedTest
    MiOSThemeTokens getTokensForTest() { return tokens; }
    MiOSBackdropView getBackdropViewForTest() { return backdropView; }
    View getHeaderPillForTest() { return headerPill; }
    View getHomeScrollForTest() { return homeScroll; }
    View getDefaultHomeBannerForTest() { return defaultHomeBanner; }
    View getBottomDockForTest() { return bottomDock; }
    ViewGroup getDockRowForTest() { return dockRow; }
    View getDrawerCardForTest() { return drawerCard; }
    View getQuickCardForTest() { return quickCard; }
    View getHeroPortalCardForTest() { return heroPortalCard; }
    View getHeroVmCardForTest() { return heroVmCard; }
    View getHeroTailscaleCardForTest() { return heroTailscaleCard; }
    boolean hasDuplicateClockViewsForTest() { return containsClockOrBatteryText(mainColumn); }
    boolean isDrawerVisibleForTest() { return drawerOverlay.getVisibility() == View.VISIBLE; }
    boolean isQuickControlVisibleForTest() { return quickOverlay.getVisibility() == View.VISIBLE; }
    boolean isLauncherPortalOpenForTest() { return portalPanel != null && portalPanel.isOpen(); }
    ViewGroup getLauncherPortalPanelForTest() { return portalPanel; }
    void openLauncherPortalForTest() { launchPortalBrowser(); }
    void openDrawerForTest() { showDrawer(); }
    void closeDrawerForTest() { hideDrawer(); }
    void openQuickControlsForTest() { showQuickControls(); }
    void setDrawerFilterForTest(LauncherModel.FilterMode mode) { setDrawerFilter(mode); }
    void setDrawerSearchForTest(String query) { drawerSearchInput.setText(query); }
    int getFavoritesColumnCountForTest() {
        if (favoritesGrid.getChildCount() > 0 && favoritesGrid.getChildAt(0) instanceof ViewGroup) {
            return ((ViewGroup) favoritesGrid.getChildAt(0)).getChildCount();
        }
        return LauncherModel.gridColumnsForOrientation(isLandscape());
    }
    String getDrawerTitleForTest() { return drawerTitle.getText() == null ? "" : drawerTitle.getText().toString(); }
    void setThemeModeForTest(PortalPreferences.ThemeMode mode) { selectThemeMode(mode); }
    void setReducedTransparencyForTest(boolean reduced) { applyReducedTransparency(reduced); }
    boolean handleBackPressForTest() { return handleBackPress(); }
}
