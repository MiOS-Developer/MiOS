package io.mios.portal;

/** Matches only normalized top-level URLs. Blank/internal events carry no Portal navigation witness. */
final class LauncherPanelNavigation {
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
