package io.mios.portal;

import android.app.Activity;
import android.graphics.Color;
import android.net.http.SslError;
import android.os.Build;
import android.util.Log;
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

import java.util.EnumSet;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Consumer;
import java.util.function.BooleanSupplier;

import static android.view.ViewGroup.LayoutParams.MATCH_PARENT;
import static android.view.ViewGroup.LayoutParams.WRAP_CONTENT;

/** One lazy, ordinary WebView layered over the launcher's existing wallpaper. */
final class LauncherPortalPanel extends LinearLayout {
    enum State { IDLE, LOADING, READY, ERROR }
    private enum Failure { ADDRESS, STARTUP, TIMEOUT, NAVIGATION, NETWORK, TLS, HTTP, RENDERER }
    private enum Start { FIRST, RETRY, ADDRESS_CHANGED }
    private enum Visual { COMMIT_URL_MISMATCH, COMMIT_PENDING_MISMATCH, FINISH_MISMATCH,
        FALLBACK_QUEUED, FALLBACK_READY, FALLBACK_UNAVAILABLE }
    private static final AtomicInteger NEXT_PANEL = new AtomicInteger();
    private final int panel = NEXT_PANEL.incrementAndGet();
    private final EnumSet<Visual> loggedVisual = EnumSet.noneOf(Visual.class);
    private final LauncherPanelNavigation navigation = new LauncherPanelNavigation();
    private Failure lastFailure;
    private boolean retryHomeOnConnect;
    private final Runnable reconnectHome = this::retryDisconnectedHome;
    private final EnumSet<Failure> loggedIgnored = EnumSet.noneOf(Failure.class);

    private final Activity owner;
    private final PortalPreferences prefs;
    private final View rootReference;
    private final MiOSGlassLayerDrawable.BackdropProvider backdrop;
    private final Consumer<String> externalNavigation;
    private final BooleanSupplier backdropRendererLive;
    private final PortalNativeBackdrop.Diagnostics backdropDiagnostics =
            new PortalNativeBackdrop.Diagnostics(PortalNativeBackdrop.Host.INLINE);
    private final Button retry;
    private final TextView status;
    private final FrameLayout page, statusCover;
    private MiOSThemeTokens tokens;
    private WebView browser;
    private String homeUrl = "";
    private State state = State.IDLE;
    private boolean open, hostResumed, browserResumed;
    private int presentationGeneration;
    private long visualTicket;
    private boolean visualCheckQueued;
    private final Runnable ensureContent = this::ensureContent;
    private final Runnable loadTimeout = () -> {
        if (!hasVisiblePendingLoad()) return;
        browser.stopLoading();
        fail(Failure.TIMEOUT);
    };

    LauncherPortalPanel(Activity owner, PortalPreferences prefs, MiOSThemeTokens tokens,
                        View rootReference, MiOSGlassLayerDrawable.BackdropProvider backdrop,
                        Consumer<String> externalNavigation, BooleanSupplier backdropRendererLive) {
        super(owner);
        this.owner = owner;
        this.prefs = prefs;
        this.tokens = tokens;
        this.rootReference = rootReference;
        this.backdrop = backdrop;
        this.externalNavigation = externalNavigation;
        this.backdropRendererLive = backdropRendererLive;
        setOrientation(VERTICAL);
        setVisibility(GONE);
        setBackgroundColor(Color.TRANSPARENT);
        setClickable(true);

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
        setPadding(left, top, right, bottom);
    }

    void applyTokens(MiOSThemeTokens updated) {
        tokens = updated;
        retry.setTextColor(tokens.textPrimary);
        retry.setMinHeight(Math.max(tokens.touchTargetPx, tokens.dp(48f)));
        retry.setBackground(new MiOSGlassLayerDrawable(retry, rootReference, tokens,
                MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, backdrop));
        status.setTextColor(tokens.textPrimary);
        status.setTextSize(tokens.fsBaseSp);
        status.setPadding(tokens.gapPx, tokens.gapPx, tokens.gapPx, tokens.gapPx);
        status.setBackground(new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.RAISED, tokens.cornerRadiusPx, false));
        refreshStatusCover();
        if (browser != null) updateBackdrop(browser, browser.getUrl());
    }

    void onNetworkAvailable() {
        if (!open || !hostResumed || !retryHomeOnConnect) return;
        removeCallbacks(reconnectHome);
        postDelayed(reconnectHome, 750L);
    }

    private void retryDisconnectedHome() {
        if (!open || !hostResumed || !retryHomeOnConnect || state != State.ERROR
                || navigation.hasCommittedPage() || !homeUrl.equals(prefs.getPortalHomeUrl())) return;
        retryHomeOnConnect = false;
        state = State.IDLE;
        ensureContent();
    }

    void showPanel() {
        if (open) return;
        open = true;
        onNetworkAvailable();
        if (state == State.IDLE || !homeUrl.equals(prefs.getPortalHomeUrl())) setState(State.LOADING);
        setVisibility(VISIBLE);
        syncBrowserLifecycle();
        syncLoadDeadline();
        scheduleContent();
    }

    void hidePanel() {
        if (!open) return;
        open = false;
        removeCallbacks(reconnectHome);
        invalidateVisualCheck();
        presentationGeneration++;
        removeCallbacks(ensureContent);
        syncLoadDeadline();
        syncBrowserLifecycle();
        setVisibility(GONE);
    }

    void setHostResumed(boolean value) {
        if (hostResumed == value) return;
        hostResumed = value;
        syncLoadDeadline();
        syncBrowserLifecycle();
        if (value && open) {
            scheduleContent();
            onNetworkAvailable();
        }
        if (!value) removeCallbacks(reconnectHome);
        if (!value) {
            invalidateVisualCheck();
            removeCallbacks(ensureContent);
        }
    }

    private boolean hasVisiblePendingLoad() {
        return browser != null && navigation.shouldArmDeadline(open, hostResumed, state == State.LOADING);
    }

    private void syncLoadDeadline() {
        removeCallbacks(loadTimeout);
        if (hasVisiblePendingLoad()) postDelayed(loadTimeout, 20_000L);
    }

    private void scheduleContent() {
        removeCallbacks(ensureContent);
        // The loading indicator and current wallpaper are allowed to draw first.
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
        if (!requested.isAllowed()) { fail(Failure.ADDRESS); return; }
        boolean changed = !requested.normalizedUrl.equals(homeUrl);
        if (state == State.ERROR && !changed) return;
        if (state == State.READY && !changed) {
            if (browser != null) updateBackdrop(browser, browser.getUrl());
            return;
        }
        Start start = homeUrl.isEmpty() ? Start.FIRST : changed ? Start.ADDRESS_CHANGED : Start.RETRY;
        homeUrl = requested.normalizedUrl;
        try {
            if (browser == null) {
                browser = new WebView(owner);
                browserResumed = true; // A newly attached WebView starts resumed.
                configure(browser);
                page.addView(browser, 0, new FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT));
                changed = true;
            }
            if (changed || state == State.IDLE) {
                presentationGeneration++;
                invalidateVisualCheck();
                navigation.reset();
                navigation.begin(normalizedPortal(homeUrl));
                lastFailure = null;
                retryHomeOnConnect = false;
                removeCallbacks(reconnectHome);
                loggedIgnored.clear();
                loggedVisual.clear();
                Log.i("MiOSLauncherPortal", "panel=" + panel + " start=" + start.name());
                setState(State.LOADING);
                browser.setBackgroundColor(tokens.pageBg | 0xff000000);
                browser.loadUrl(homeUrl); // Retry starts a new explicit GET, never resubmits a form.
                syncLoadDeadline();
            } else if (state == State.LOADING) {
                requestFinishedVisualCheck(browser);
            }
        } catch (RuntimeException unavailable) {
            destroyBrowser();
            fail(Failure.STARTUP);
        }
    }

    private void fail(Failure failure) {
        if (state != State.ERROR || lastFailure != failure) {
            // App diagnostic only: no URL, response body, title, cookies or arbitrary error text.
            Log.i("MiOSLauncherPortal", "panel=" + panel + " reason=" + failure.name() + " state=" + state.name()
                    + " visible=" + (open && hostResumed));
        }
        retryHomeOnConnect = false;
        lastFailure = failure;
        setState(State.ERROR);
    }

    private String normalizedPortal(String url) {
        return LauncherPanelNavigation.witnessUrl(url, prefs.getPortalOrigin());
    }

    private void mainFrameFailure(WebView view, String failedUrl, Failure failure) {
        if (view != browser || state == State.ERROR) return;
        if (navigation.shouldReplaceWithError(normalizedPortal(failedUrl), normalizedPortal(view.getUrl()),
                open && hostResumed)) {
            fail(failure);
        } else if (loggedIgnored.add(failure)) {
            Log.i("MiOSLauncherPortal", "panel=" + panel + " ignored=" + failure.name() + " state=" + state.name()
                    + " visible=" + (open && hostResumed));
        }
    }

    private void setState(State value) {
        state = value;
        if (value != State.LOADING) {
            removeCallbacks(loadTimeout);
            invalidateVisualCheck();
        }
        if (browser != null) {
            browser.setVisibility(value == State.ERROR ? INVISIBLE : VISIBLE);
            browser.setImportantForAccessibility(value == State.READY
                    ? IMPORTANT_FOR_ACCESSIBILITY_AUTO : IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
        }
        // Keep the renderer visible so it can deliver onPageCommitVisible. Place an opaque
        // loading cover above it to prevent white or stale frames and accidental page taps.
        refreshStatusCover();
        int message = R.string.launcher_portal_loading;
        if (value == State.ERROR) {
            message = lastFailure == Failure.TIMEOUT ? R.string.launcher_portal_error_timeout
                    : lastFailure == Failure.TLS ? R.string.launcher_portal_error_tls
                    : lastFailure == Failure.NAVIGATION ? R.string.launcher_portal_error_navigation
                    : R.string.launcher_portal_error;
        }
        status.setText(message);
        retry.setVisibility(value == State.ERROR ? VISIBLE : GONE);
    }

    private void refreshStatusCover() {
        statusCover.setBackgroundColor(browser != null ? tokens.pageBg | 0xff000000 : Color.TRANSPARENT);
        statusCover.setVisibility(state == State.READY ? GONE : VISIBLE);
    }

    private void visualDiagnostic(Visual diagnostic) {
        if (loggedVisual.add(diagnostic)) {
            Log.i("MiOSLauncherPortal", "panel=" + panel + " visual=" + diagnostic.name()
                    + " state=" + state.name() + " visible=" + (open && hostResumed));
        }
    }

    private void invalidateVisualCheck() {
        visualTicket++;
        visualCheckQueued = false;
    }

    private void revealCommittedPage(WebView view, String normalized) {
        navigation.commit(normalized);
        setState(State.READY);
        updateBackdrop(view, view.getUrl());
    }

    private void requestFinishedVisualCheck(WebView view) {
        if (view != browser || view == null || visualCheckQueued || !view.isAttachedToWindow()) return;
        final long generation = navigation.generation();
        if (!navigation.canRevealFinished(generation, normalizedPortal(view.getUrl()), hasVisiblePendingLoad())) return;
        final long ticket = ++visualTicket;
        visualCheckQueued = true;
        try {
            // Unlike onPageFinished, this witnesses that the WebView can draw the current DOM state.
            view.postVisualStateCallback(ticket, new WebView.VisualStateCallback() {
                @Override public void onComplete(long requestId) {
                    if (view != browser || requestId != ticket || ticket != visualTicket) return;
                    visualCheckQueued = false;
                    if (!navigation.canRevealFinished(generation, normalizedPortal(view.getUrl()),
                            hasVisiblePendingLoad())) return;
                    String confirmed = navigation.finished();
                    visualDiagnostic(Visual.FALLBACK_READY);
                    revealCommittedPage(view, confirmed);
                }
            });
            visualDiagnostic(Visual.FALLBACK_QUEUED);
        } catch (RuntimeException unavailable) {
            invalidateVisualCheck();
            visualDiagnostic(Visual.FALLBACK_UNAVAILABLE);
        }
    }

    private void updateBackdrop(WebView view, String url) {
        if (view == null) return;
        view.setBackgroundColor(tokens.pageBg | 0xff000000);
        PortalUriPolicy.Origin origin = prefs.getPortalOrigin();
        if (!open || state != State.READY || !PortalNativeBackdrop.allowed(url, origin, tokens.reducedTransparency)) {
            if (open && state == State.READY) {
                backdropDiagnostics.note(tokens.reducedTransparency
                        ? PortalNativeBackdrop.Reason.NATIVE_REDUCED_TRANSPARENCY
                        : PortalNativeBackdrop.Reason.NOT_HOME);
            }
            if (open && PortalNativeBackdrop.allowed(url, origin, false)) {
                try { view.evaluateJavascript(PortalNativeBackdrop.markerScript(origin, false), null); }
                catch (RuntimeException ignored) { /* The renderer can exit before the callback. */ }
            }
            return;
        }
        final int generation = ++presentationGeneration;
        try { view.evaluateJavascript(PortalNativeBackdrop.markerScript(origin, true), result -> {
            if (generation == presentationGeneration && open && state == State.READY && view == browser
                    && java.util.Objects.equals(normalizedPortal(url), normalizedPortal(view.getUrl()))
                    && origin.equals(prefs.getPortalOrigin()) && !tokens.reducedTransparency) {
                PortalNativeBackdrop.Reason reason = PortalNativeBackdrop.decodeReason(result);
                backdropDiagnostics.note(reason);
                if (reason == PortalNativeBackdrop.Reason.READY) {
                    view.setBackgroundColor(Color.TRANSPARENT);
                    backdropDiagnostics.applied(statusCover.getVisibility() == VISIBLE, backdropRendererLive.getAsBoolean());
                }
            }
        }); } catch (RuntimeException ignored) {
            backdropDiagnostics.note(PortalNativeBackdrop.Reason.PROBE_UNAVAILABLE);
        }
    }

    @SuppressWarnings("deprecation")
    private void configure(WebView view) {
        WebSettings settings = view.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setUseWideViewPort(true);
        settings.setLoadWithOverviewMode(false);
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
                if (navigation.shouldDeferHiddenNavigation(open && hostResumed)) return true;
                PortalUriPolicy.Evaluation target = PortalUriPolicy.evaluate(
                        request.getUrl().toString(), prefs.getPortalOrigin());
                if (target.isPortal()) return false;
                if (open && hostResumed && target.isAllowed() && request.hasGesture() && !request.isRedirect()) {
                    externalNavigation.accept(target.normalizedUrl);
                } else if (state == State.LOADING && request.isRedirect() && target.isAllowed()
                        && !navigation.hasCommittedPage()) {
                    fail(Failure.NAVIGATION);
                }
                return true;
            }

            @Override public void onPageStarted(WebView wv, String url, android.graphics.Bitmap favicon) {
                if (wv != browser) return;
                if (url == null || "about:blank".equals(url)) return; // Internal renderer setup is not Portal navigation.
                if (navigation.shouldDeferHiddenNavigation(open && hostResumed)) {
                    wv.stopLoading();
                    return;
                }
                String target = normalizedPortal(url);
                presentationGeneration++;
                if (target == null) {
                    // Block foreign or invalid top-level loads, including POST changes not seen by shouldOverride.
                    wv.stopLoading();
                    if (!navigation.hasCommittedPage() || url.equals(wv.getUrl())) fail(Failure.NAVIGATION);
                    return;
                }
                invalidateVisualCheck();
                navigation.begin(target);
                wv.setBackgroundColor(tokens.pageBg | 0xff000000);
            }

            @Override public void onPageCommitVisible(WebView wv, String url) {
                if (wv != browser || state == State.ERROR) return;
                PortalUriPolicy.Evaluation raw = PortalUriPolicy.evaluate(url, prefs.getPortalOrigin());
                if (raw.isAllowed() && !raw.isPortal() && url.equals(wv.getUrl())) {
                    wv.stopLoading();
                    fail(Failure.NAVIGATION);
                    return;
                }
                String committed = normalizedPortal(url);
                String current = normalizedPortal(wv.getUrl());
                if (committed == null || !committed.equals(current)) {
                    if (state == State.LOADING) visualDiagnostic(Visual.COMMIT_URL_MISMATCH);
                    return;
                }
                if (!navigation.canCommit(committed, current)) {
                    if (state == State.LOADING) visualDiagnostic(Visual.COMMIT_PENDING_MISMATCH);
                    return;
                }
                revealCommittedPage(wv, committed);
            }

            @Override public void onPageFinished(WebView wv, String url) {
                if (wv != browser || url == null) return;
                if (state == State.READY && normalizedPortal(url) != null
                        && normalizedPortal(url).equals(normalizedPortal(wv.getUrl()))) {
                    updateBackdrop(wv, wv.getUrl());
                } else if (state == State.LOADING) {
                    // Same WebView, exact configured HTTPS origin and exact pending/current URL.
                    if (navigation.noteFinished(normalizedPortal(url), normalizedPortal(wv.getUrl()))) {
                        requestFinishedVisualCheck(wv);
                    } else {
                        visualDiagnostic(Visual.FINISH_MISMATCH);
                    }
                }
            }

            @Override public void onReceivedError(WebView wv, WebResourceRequest request, WebResourceError error) {
                if (!request.isForMainFrame() || wv != browser || state == State.ERROR) return;
                String url = request.getUrl().toString();
                int code = error.getErrorCode();
                mainFrameFailure(wv, url, code == ERROR_FAILED_SSL_HANDSHAKE ? Failure.TLS : Failure.NETWORK);
                retryHomeOnConnect = state == State.ERROR && !navigation.hasCommittedPage()
                        && LauncherPanelNavigation.canReconnectHome(request.getMethod(), url, homeUrl,
                                prefs.getPortalOrigin(), code);
            }

            @Override public void onReceivedHttpError(WebView wv, WebResourceRequest request, WebResourceResponse response) {
                if (request.isForMainFrame() && response.getStatusCode() >= 500) {
                    mainFrameFailure(wv, request.getUrl().toString(), Failure.HTTP);
                }
            }

            @Override public void onReceivedSslError(WebView wv, SslErrorHandler handler, SslError error) {
                handler.cancel();
                // SSL callbacks alone may be for subresources; main-frame errors carry a request witness.
            }

            @Override public boolean onRenderProcessGone(WebView wv, RenderProcessGoneDetail detail) {
                if (wv == browser) {
                    destroyBrowser();
                    fail(Failure.RENDERER);
                }
                return true;
            }
        });
    }

    void destroyBrowser() {
        removeCallbacks(reconnectHome);
        retryHomeOnConnect = false;
        removeCallbacks(loadTimeout);
        removeCallbacks(ensureContent);
        invalidateVisualCheck();
        if (browser == null) return;
        WebView old = browser;
        browser = null;
        browserResumed = false;
        navigation.reset();
        presentationGeneration++;
        page.removeView(old);
        old.destroy();
    }
}
