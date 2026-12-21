package io.mios.portal;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * Pure-Java multi-tab state model for the MiOS Portal browser.
 * Handles tab creation, selection, closing, error state, and deterministic
 * state serialization/restoration across activity recreation.
 */
public final class TabModel {

    public static final int MAX_TABS = 20;

    public enum ErrorKind {
        NONE,
        OFFLINE,
        TLS,
        CLEARTEXT,
        BLOCKED_SCHEME,
        CREDENTIALS,
        INVALID_URL,
        RENDERER_GONE
    }

    public static final class Tab {
        public final int id;
        public String url;
        public String title;
        public String committedOrigin;
        public boolean isPortal;
        public boolean lookalikeWarning;
        public boolean isLoading;
        public int progress;
        public boolean canGoBack;
        public boolean canGoForward;
        public ErrorKind errorKind = ErrorKind.NONE;
        public String errorTitle = "";
        public String errorDetail = "";
        public String failedUrl = "";

        Tab(int id, String url, String title) {
            this.id = id;
            this.url = url == null ? "" : url;
            this.title = (title == null || title.isEmpty()) ? "New tab" : title;
            this.committedOrigin = "";
        }

        public String displayLabel() {
            if (title != null && !title.trim().isEmpty() && !"New tab".equals(title)) {
                return title.trim();
            }
            if (committedOrigin != null && !committedOrigin.isEmpty()) {
                return committedOrigin;
            }
            return url.isEmpty() ? "New tab" : url;
        }
    }

    private final List<Tab> tabs = new ArrayList<>();
    private int nextId = 1;
    private int activeTabId = -1;

    public List<Tab> getTabs() {
        return Collections.unmodifiableList(tabs);
    }

    public int count() {
        return tabs.size();
    }

    public int getActiveTabId() {
        return activeTabId;
    }

    public Tab getActiveTab() {
        return findById(activeTabId);
    }

    public Tab findById(int id) {
        for (Tab t : tabs) {
            if (t.id == id) return t;
        }
        return null;
    }

    public Tab createTab(String url, String title, boolean select) {
        if (tabs.size() >= MAX_TABS) {
            // Reuse oldest non-active tab? Refuse silently and return active tab? Better: return null so caller informs user.
            return null;
        }
        Tab tab = new Tab(nextId++, url, title);
        tabs.add(tab);
        if (select || activeTabId == -1) {
            activeTabId = tab.id;
        }
        return tab;
    }

    /** Open the configured exact home without repurposing any existing browsing tab. */
    public Tab openHomeTab(String homeUrl, String title) {
        PortalUriPolicy.Evaluation home = PortalUriPolicy.evaluate(homeUrl, null);
        if (!home.isAllowed()) return null;
        Tab active = getActiveTab();
        if (active != null && isExactHome(active, home.normalizedUrl)) return active;
        for (Tab tab : tabs) {
            if (isExactHome(tab, home.normalizedUrl)) {
                selectTab(tab.id);
                return tab;
            }
        }
        return createTab(home.normalizedUrl, title, true);
    }

    private static boolean isExactHome(Tab tab, String normalizedHome) {
        PortalUriPolicy.Evaluation current = PortalUriPolicy.evaluate(tab.url, null);
        return current.isAllowed() && normalizedHome.equals(current.normalizedUrl);
    }

    public boolean selectTab(int id) {
        if (findById(id) == null) return false;
        activeTabId = id;
        return true;
    }

    /**
     * Close a tab by ID. If the closed tab was active, selects the neighbor tab.
     * If it was the last remaining tab, automatically opens a fresh tab pointing
     * to {@code fallbackHomeUrl} so the browser always has an active tab.
     */
    public Tab closeTab(int id, String fallbackHomeUrl) {
        int index = -1;
        for (int i = 0; i < tabs.size(); i++) {
            if (tabs.get(i).id == id) {
                index = i;
                break;
            }
        }
        if (index < 0) return getActiveTab();
        tabs.remove(index);
        if (tabs.isEmpty()) {
            return createTab(fallbackHomeUrl, "New tab", true);
        }
        if (activeTabId == id) {
            int nextIndex = Math.min(index, tabs.size() - 1);
            activeTabId = tabs.get(nextIndex).id;
        }
        return getActiveTab();
    }

    public void updateCommitted(int id, String url, String originDisplay, boolean isPortal, boolean lookalikeWarning) {
        Tab t = findById(id);
        if (t == null) return;
        if (url != null) t.url = url;
        t.committedOrigin = originDisplay == null ? "" : originDisplay;
        t.isPortal = isPortal;
        t.lookalikeWarning = lookalikeWarning;
    }

    public void updateError(int id, ErrorKind kind, String title, String detail, String failedUrl) {
        Tab t = findById(id);
        if (t == null) return;
        t.errorKind = kind == null ? ErrorKind.NONE : kind;
        t.errorTitle = title == null ? "" : title;
        t.errorDetail = detail == null ? "" : detail;
        t.failedUrl = failedUrl == null ? "" : failedUrl;
        t.isLoading = false;
    }

    public void clearError(int id) {
        updateError(id, ErrorKind.NONE, "", "", "");
    }

    /**
     * Serialize tab list, active ID, and next ID into a compact line-safe format
     * requiring zero external JSON library dependencies.
     */
    public String serialize() {
        StringBuilder sb = new StringBuilder();
        sb.append("v1|").append(nextId).append('|').append(activeTabId).append('\n');
        for (Tab t : tabs) {
            sb.append(t.id).append('|')
                    .append(esc(t.url)).append('|')
                    .append(esc(t.title)).append('|')
                    .append(esc(t.committedOrigin)).append('|')
                    .append(t.isPortal ? '1' : '0').append('|')
                    .append(t.lookalikeWarning ? '1' : '0').append('|')
                    .append(t.errorKind.name()).append('|')
                    .append(esc(t.errorTitle)).append('|')
                    .append(esc(t.errorDetail)).append('|')
                    .append(esc(t.failedUrl)).append('\n');
        }
        return sb.toString();
    }

    /** Restore model state from {@link #serialize()}, falling back to a single home tab on invalid data. */
    public static TabModel deserialize(String data, String fallbackHomeUrl) {
        TabModel model = new TabModel();
        if (data == null || data.isEmpty()) {
            model.createTab(fallbackHomeUrl, "New tab", true);
            return model;
        }
        String[] lines = data.split("\n");
        if (lines.length < 1 || !lines[0].startsWith("v1|")) {
            model.createTab(fallbackHomeUrl, "New tab", true);
            return model;
        }
        try {
            String[] header = lines[0].split("\\|", -1);
            int savedNextId = Integer.parseInt(header[1]);
            int savedActiveId = Integer.parseInt(header[2]);
            int maxId = 0;
            for (int i = 1; i < lines.length && model.tabs.size() < MAX_TABS; i++) {
                String line = lines[i];
                if (line.isEmpty()) continue;
                String[] parts = splitEscaped(line);
                if (parts.length < 10) continue;
                int id = Integer.parseInt(parts[0]);
                Tab tab = new Tab(id, unesc(parts[1]), unesc(parts[2]));
                tab.committedOrigin = unesc(parts[3]);
                tab.isPortal = "1".equals(parts[4]);
                tab.lookalikeWarning = "1".equals(parts[5]);
                try {
                    tab.errorKind = ErrorKind.valueOf(parts[6]);
                } catch (IllegalArgumentException ignored) {
                    tab.errorKind = ErrorKind.NONE;
                }
                tab.errorTitle = unesc(parts[7]);
                tab.errorDetail = unesc(parts[8]);
                tab.failedUrl = unesc(parts[9]);
                model.tabs.add(tab);
                if (id > maxId) maxId = id;
            }
            model.nextId = Math.max(savedNextId, maxId + 1);
            if (!model.tabs.isEmpty()) {
                model.activeTabId = model.findById(savedActiveId) != null ? savedActiveId : model.tabs.get(0).id;
            } else {
                model.createTab(fallbackHomeUrl, "New tab", true);
            }
        } catch (RuntimeException e) {
            TabModel fallback = new TabModel();
            fallback.createTab(fallbackHomeUrl, "New tab", true);
            return fallback;
        }
        return model;
    }

    private static String esc(String s) {
        if (s == null || s.isEmpty()) return "";
        StringBuilder out = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\') out.append("\\\\");
            else if (c == '|') out.append("\\p");
            else if (c == '\n') out.append("\\n");
            else if (c == '\r') out.append("\\r");
            else out.append(c);
        }
        return out.toString();
    }

    private static String unesc(String s) {
        if (s == null || s.isEmpty()) return "";
        StringBuilder out = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\' && i + 1 < s.length()) {
                char n = s.charAt(++i);
                if (n == '\\') out.append('\\');
                else if (n == 'p') out.append('|');
                else if (n == 'n') out.append('\n');
                else if (n == 'r') out.append('\r');
                else out.append(n);
            } else {
                out.append(c);
            }
        }
        return out.toString();
    }

    private static String[] splitEscaped(String line) {
        // Escaped pipes are encoded as \p so plain '|' is always a field separator.
        return line.split("\\|", -1);
    }
}
