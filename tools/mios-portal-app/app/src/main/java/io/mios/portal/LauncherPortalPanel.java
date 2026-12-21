package io.mios.portal;

import android.app.Activity;
import android.graphics.Color;
import android.net.http.SslError;
import android.os.Build;
import android.view.Gravity;
import android.view.View;
import android.webkit.CookieManager;
import android.webkit.PermissionRequest;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.SslErrorHandler;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.util.function.Consumer;

import static android.view.ViewGroup.LayoutParams.MATCH_PARENT;
import static android.view.ViewGroup.LayoutParams.WRAP_CONTENT;

/** One lazy, ordinary WebView layered over the launcher's existing wallpaper. */
final class LauncherPortalPanel extends LinearLayout {
    enum State { IDLE, LOADING, READY, ERROR }

    private final Activity owner;
    private final PortalPreferences prefs;
    private final View rootReference;
    private final MiOSGlassLayerDrawable.BackdropProvider backdrop;
    private final Consumer<String> externalNavigation;
    private final Button home, retry;
    private final TextView status;
    private final FrameLayout page, statusCover;
    private MiOSThemeTokens tokens;
    private WebView browser;
    private String homeUrl = "";
    private State state = State.IDLE;
    private boolean open, hostResumed, browserResumed;
    private int presentationGeneration;
    private final Runnable ensureContent = this::ensureContent;
    private final Runnable loadTimeout = () -> {
        if (state != State.LOADING || browser == null) return;
        browser.stopLoading();
        setState(State.ERROR);
    };

    LauncherPortalPanel(Activity owner, PortalPreferences prefs, MiOSThemeTokens tokens,
                        View rootReference, MiOSGlassLayerDrawable.BackdropProvider backdrop,
                        Runnable goHome, Consumer<String> externalNavigation) {
        super(owner);
        this.owner = owner;
        this.prefs = prefs;
        this.tokens = tokens;
        this.rootReference = rootReference;
        this.backdrop = backdrop;
        this.externalNavigation = externalNavigation;
        setOrientation(VERTICAL);
        setVisibility(GONE);
        setBackgroundColor(Color.TRANSPARENT);
        setClickable(true);

        home = new Button(owner);
        home.setText(R.string.launcher_portal_return_home);
        home.setAllCaps(false);
        home.setOnClickListener(v -> goHome.run());
        addView(home, new LayoutParams(WRAP_CONTENT, WRAP_CONTENT, 0f));
        LayoutParams header = (LayoutParams) home.getLayoutParams();
        header.gravity = Gravity.CENTER_HORIZONTAL;
        home.setLayoutParams(header);

        page = new FrameLayout(owner);
        addView(page, new LayoutParams(MATCH_PARENT, 0, 1f));
        statusCover = new FrameLayout(owner);
        statusCover.setClickable(true);
        LinearLayout message = new LinearLayout(owner);
        message.setOrientation(VERTICAL);
        message.setGravity(Gravity.CENTER_HORIZONTAL);
        status = new TextView(owner);
        status.setGravity(Gravity.CENTER);
        status.setAccessibilityLiveRegion(ACCESSIBILITY_LIVE_REGION_POLITE);
        message.addView(status, new LayoutParams(WRAP_CONTENT, WRAP_CONTENT));
        retry = new Button(owner);
        retry.setText(R.string.action_retry);
        retry.setAllCaps(false);
        retry.setOnClickListener(v -> {
            state = State.IDLE;
            ensureContent();
        });
        message.addView(retry, new LayoutParams(WRAP_CONTENT, WRAP_CONTENT));
        statusCover.addView(message, new FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.CENTER));
        page.addView(statusCover, new FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT));
        applyTokens(tokens);
        setState(State.IDLE);
    }

    boolean isOpen() { return open; }

    void setSafeInsets(int left, int top, int right, int bottom) {
        int edge = Math.round(tokens.edgeMarginPx);
        setPadding(left, top + edge, right, bottom);
    }

    void applyTokens(MiOSThemeTokens updated) {
        tokens = updated;
        for (Button button : new Button[]{home, retry}) {
            button.setTextColor(tokens.textPrimary);
            button.setMinHeight(Math.max(tokens.touchTargetPx, tokens.dp(48f)));
            button.setBackground(new MiOSGlassLayerDrawable(button, rootReference, tokens,
                    MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, backdrop));
        }
        status.setTextColor(tokens.textPrimary);
        status.setTextSize(tokens.fsBaseSp);
        status.setPadding(tokens.gapPx, tokens.gapPx, tokens.gapPx, tokens.gapPx);
        status.setBackground(new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, false));
        refreshStatusCover();
        if (browser != null) updateBackdrop(browser, browser.getUrl());
    }

    void showPanel() {
        if (open) return;
        open = true;
        if (state == State.IDLE || !homeUrl.equals(prefs.getPortalHomeUrl())) setState(State.LOADING);
        setVisibility(VISIBLE);
        syncBrowserLifecycle();
        scheduleContent();
    }

    void hidePanel() {
        if (!open) return;
        open = false;
        presentationGeneration++;
        removeCallbacks(ensureContent);
        syncBrowserLifecycle();
        setVisibility(GONE);
    }

    void setHostResumed(boolean value) {
        hostResumed = value;
        syncBrowserLifecycle();
        if (value && open) scheduleContent();
        if (!value) removeCallbacks(ensureContent);
    }

    private void scheduleContent() {
        removeCallbacks(ensureContent);
        // The Home button/loading indicator and current wallpaper are allowed to draw first.
        postDelayed(ensureContent, Math.max(32, tokens.panelTransitionMs));
    }

    private void syncBrowserLifecycle() {
        if (browser == null) return;
        boolean shouldResume = open && hostResumed;
        if (shouldResume == browserResumed) return;
        browserResumed = shouldResume;
        if (shouldResume) browser.onResume();
        else browser.onPause(); // Never globally pause WebView timers; browser tabs may be in use.
    }

    private void ensureContent() {
        if (!open || !hostResumed) return;
        PortalUriPolicy.Evaluation requested = PortalUriPolicy.evaluate(prefs.getPortalHomeUrl(), null);
        if (!requested.isAllowed()) { setState(State.ERROR); return; }
        boolean changed = !requested.normalizedUrl.equals(homeUrl);
        try {
            if (browser == null) {
                browser = new WebView(owner);
                browserResumed = true; // A newly attached WebView starts resumed.
                configure(browser);
                page.addView(browser, 0, new FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT));
                changed = true;
            }
            if (changed || state == State.IDLE) {
                homeUrl = requested.normalizedUrl;
                presentationGeneration++;
                setState(State.LOADING);
                browser.setBackgroundColor(tokens.pageBg | 0xff000000);
                browser.loadUrl(homeUrl); // Retry starts a new explicit GET, never resubmits a form.
                removeCallbacks(loadTimeout);
                postDelayed(loadTimeout, 20_000L);
            } else if (state == State.READY) {
                updateBackdrop(browser, browser.getUrl());
            }
        } catch (RuntimeException unavailable) {
            destroyBrowser();
            setState(State.ERROR);
        }
    }

    private void setState(State value) {
        state = value;
        if (value != State.LOADING) removeCallbacks(loadTimeout);
        if (browser != null) browser.setVisibility(value == State.ERROR ? INVISIBLE : VISIBLE);
        // Keep the renderer visible so it can deliver onPageCommitVisible. Place an opaque
        // loading cover above it to prevent white or stale frames and accidental page taps.
        refreshStatusCover();
        status.setText(value == State.ERROR ? R.string.launcher_portal_error : R.string.launcher_portal_loading);
        retry.setVisibility(value == State.ERROR ? VISIBLE : GONE);
    }

    private void refreshStatusCover() {
        statusCover.setBackgroundColor(browser != null ? tokens.pageBg | 0xff000000 : Color.TRANSPARENT);
        statusCover.setVisibility(state == State.READY ? GONE : VISIBLE);
    }

    private void updateBackdrop(WebView view, String url) {
        if (view == null) return;
        view.setBackgroundColor(tokens.pageBg | 0xff000000);
        PortalUriPolicy.Origin origin = prefs.getPortalOrigin();
        if (!open || state != State.READY || !PortalNativeBackdrop.allowed(url, origin, tokens.reducedTransparency)) {
            if (PortalNativeBackdrop.allowed(url, origin, false)) {
                view.evaluateJavascript(PortalNativeBackdrop.markerScript(origin, false), null);
            }
            return;
        }
        final int generation = ++presentationGeneration;
        view.evaluateJavascript(PortalNativeBackdrop.markerScript(origin, true), result -> {
            if (generation == presentationGeneration && open && state == State.READY && view == browser
                    && "true".equals(result) && url.equals(view.getUrl())
                    && origin.equals(prefs.getPortalOrigin()) && !tokens.reducedTransparency) {
                view.setBackgroundColor(Color.TRANSPARENT);
            }
        });
    }

    @SuppressWarnings("deprecation")
    private void configure(WebView view) {
        WebSettings settings = view.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setAllowFileAccessFromFileURLs(false);
        settings.setAllowUniversalAccessFromFileURLs(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settings.setGeolocationEnabled(false);
        settings.setMediaPlaybackRequiresUserGesture(true);
        settings.setSupportMultipleWindows(false);
        if (Build.VERSION.SDK_INT >= 26) settings.setSafeBrowsingEnabled(true);
        CookieManager.getInstance().setAcceptThirdPartyCookies(view, false);
        view.setWebChromeClient(new WebChromeClient() {
            @Override public void onPermissionRequest(PermissionRequest request) { request.deny(); }
        });
        view.setWebViewClient(new WebViewClient() {
            @Override public boolean shouldOverrideUrlLoading(WebView wv, WebResourceRequest request) {
                if (!request.isForMainFrame()) return false;
                PortalUriPolicy.Evaluation target = PortalUriPolicy.evaluate(
                        request.getUrl().toString(), prefs.getPortalOrigin());
                if (target.isPortal()) return false;
                if (open && hostResumed && target.isAllowed() && request.hasGesture() && !request.isRedirect()) {
                    externalNavigation.accept(target.normalizedUrl);
                } else if (state == State.LOADING) {
                    setState(State.ERROR);
                }
                return true;
            }

            @Override public void onPageStarted(WebView wv, String url, android.graphics.Bitmap favicon) {
                if (wv != browser) return;
                presentationGeneration++;
                if (!PortalUriPolicy.evaluate(url, prefs.getPortalOrigin()).isPortal()) {
                    wv.stopLoading();
                    setState(State.ERROR);
                    return;
                }
                wv.setBackgroundColor(tokens.pageBg | 0xff000000);
            }

            @Override public void onPageCommitVisible(WebView wv, String url) {
                if (wv != browser || state == State.ERROR) return;
                PortalUriPolicy.Origin origin = prefs.getPortalOrigin();
                PortalUriPolicy.Evaluation committed = PortalUriPolicy.evaluate(url, origin);
                PortalUriPolicy.Evaluation current = PortalUriPolicy.evaluate(wv.getUrl(), origin);
                if (!committed.isAllowed() || !committed.normalizedUrl.equals(current.normalizedUrl)) return;
                if (!committed.isPortal()) {
                    wv.stopLoading();
                    setState(State.ERROR);
                    return;
                }
                setState(State.READY);
                updateBackdrop(wv, url);
            }

            @Override public void onPageFinished(WebView wv, String url) {
                if (wv == browser && state == State.READY && url.equals(wv.getUrl())) updateBackdrop(wv, url);
            }

            @Override public void onReceivedError(WebView wv, WebResourceRequest request, WebResourceError error) {
                if (wv == browser && request.isForMainFrame()) setState(State.ERROR);
            }

            @Override public void onReceivedHttpError(WebView wv, WebResourceRequest request, WebResourceResponse response) {
                if (wv == browser && request.isForMainFrame() && response.getStatusCode() >= 500) setState(State.ERROR);
            }

            @Override public void onReceivedSslError(WebView wv, SslErrorHandler handler, SslError error) {
                handler.cancel();
                if (wv == browser && state == State.LOADING) setState(State.ERROR);
            }

            @Override public boolean onRenderProcessGone(WebView wv, RenderProcessGoneDetail detail) {
                if (wv == browser) {
                    destroyBrowser();
                    setState(State.ERROR);
                }
                return true;
            }
        });
    }

    void destroyBrowser() {
        removeCallbacks(loadTimeout);
        removeCallbacks(ensureContent);
        if (browser == null) return;
        WebView old = browser;
        browser = null;
        browserResumed = false;
        presentationGeneration++;
        page.removeView(old);
        old.destroy();
    }
}
