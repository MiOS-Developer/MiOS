package io.mios.portal;

/** Matches only normalized top-level URLs. Blank/internal events carry no Portal navigation witness. */
final class LauncherPanelNavigation {
    static String witnessUrl(String url, PortalUriPolicy.Origin origin) {
        PortalUriPolicy.Evaluation result = PortalUriPolicy.evaluate(url, origin);
        if (!result.isPortal()) return null;
        // Portal Home rewrites only its SPA fragment before WebView reports the first frame.
        // Keep the exact origin, query, and every non-Home document URL unchanged.
        String normalized = result.normalizedUrl;
        int fragment = normalized.indexOf('#');
        if (fragment >= 0 && PortalSwipeContract.isHomeUrl(normalized, origin)) {
            return normalized.substring(0, fragment);
        }
        return normalized;
    }

    // A transport change can restore the configured landing page. Never replay a
    // form, a signed URL, a deep link, or a different site's request.
    static boolean canReconnectHome(String method, String failed, String home,
                                    PortalUriPolicy.Origin origin, int errorCode) {
        if (!"GET".equals(method) || failed == null || !failed.equals(home)
                || failed.indexOf('?') >= 0 || failed.indexOf('#') >= 0
                || !PortalSwipeContract.isHomeUrl(failed, origin)) return false;
        return errorCode == android.webkit.WebViewClient.ERROR_HOST_LOOKUP
                || errorCode == android.webkit.WebViewClient.ERROR_CONNECT
                || errorCode == android.webkit.WebViewClient.ERROR_TIMEOUT
                || errorCode == android.webkit.WebViewClient.ERROR_IO;
    }

    private String pending;
    private String committed;
    private String finished;
    private long generation;

    void begin(String url) { pending = url; finished = null; generation++; }
    void commit(String url) { committed = url; pending = finished = null; generation++; }
    void reset() { pending = committed = finished = null; generation++; }

    long generation() { return generation; }
    String finished() { return finished; }

    boolean noteFinished(String candidate, String current) {
        if (pending == null || !pending.equals(candidate) || !pending.equals(current)) return false;
        finished = pending;
        return true;
    }

    boolean canRevealFinished(long witnessedGeneration, String current, boolean visibleLoading) {
        return visibleLoading && witnessedGeneration == generation
                && pending != null && pending.equals(finished) && pending.equals(current);
    }

    boolean shouldReplaceWithError(String failed, String current, boolean visible) {
        if (failed == null || !failed.equals(pending)) return false;
        // A previously committed page is still the last good state when a hidden or stale load fails.
        if (committed != null && (!visible || committed.equals(current) && !committed.equals(failed))) return false;
        return current == null || failed.equals(current);
    }

    boolean canCommit(String candidate, String current) {
        return candidate != null && candidate.equals(current)
                && (pending == null || pending.equals(candidate));
    }

    boolean shouldDeferHiddenNavigation(boolean visible) { return !visible && committed != null; }

    boolean shouldArmDeadline(boolean open, boolean hostResumed, boolean loading) {
        return open && hostResumed && loading && pending != null;
    }

    boolean hasCommittedPage() { return committed != null; }
}
