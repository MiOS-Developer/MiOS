package io.mios.portal;

import java.util.Locale;
import java.util.Objects;

/**
 * Pure-Java representation of a launchable application entry in the MiOS Glass Homescreen.
 * Decoupled from Android framework classes so ranking, filtering, and persistence stay JVM-testable.
 */
public final class LauncherAppEntry {

    public final String packageName;
    public final String className;
    public final String componentKey;
    public final String label;
    public final boolean isSystemOrMios;
    public final boolean isSynthetic;
    final String lowerLabel;
    final String lowerPackage;

    public LauncherAppEntry(
            String packageName,
            String className,
            String label,
            boolean isSystemOrMios,
            boolean isSynthetic) {
        this.packageName = packageName == null ? "" : packageName;
        this.className = className == null ? "" : className;
        this.componentKey = makeKey(this.packageName, this.className);
        String resolvedLabel = (label == null || label.trim().isEmpty()) ? this.packageName : label.trim();
        this.label = resolvedLabel;
        this.isSystemOrMios = isSystemOrMios;
        this.isSynthetic = isSynthetic;
        this.lowerLabel = resolvedLabel.toLowerCase(Locale.ROOT);
        this.lowerPackage = this.packageName.toLowerCase(Locale.ROOT);
    }

    public static String makeKey(String packageName, String className) {
        return (packageName == null ? "" : packageName) + "/" + (className == null ? "" : className);
    }

    /**
     * Computes match rank for a lowercased query:
     * lower rank is a better match; {@code -1} means no match.
     */
    public int matchRank(String lowerQuery) {
        if (lowerQuery == null || lowerQuery.isEmpty()) {
            return 0;
        }
        if (lowerLabel.equals(lowerQuery)) {
            return 0;
        }
        if (lowerLabel.startsWith(lowerQuery)) {
            return 1;
        }
        int idx = 0;
        while ((idx = lowerLabel.indexOf(' ', idx)) >= 0) {
            if (idx + 1 < lowerLabel.length() && lowerLabel.startsWith(lowerQuery, idx + 1)) {
                return 2;
            }
            idx++;
        }
        if (lowerLabel.contains(lowerQuery)) {
            return 3;
        }
        if (lowerPackage.contains(lowerQuery)) {
            return 4;
        }
        return -1;
    }

    public boolean matchesQuery(String query) {
        if (query == null) return true;
        String norm = query.trim().toLowerCase(Locale.ROOT);
        return matchRank(norm) >= 0;
    }

    @Override
    public boolean equals(Object o) {
        if (this == o) return true;
        if (!(o instanceof LauncherAppEntry)) return false;
        LauncherAppEntry other = (LauncherAppEntry) o;
        return componentKey.equals(other.componentKey);
    }

    @Override
    public int hashCode() {
        return Objects.hash(componentKey);
    }

    @Override
    public String toString() {
        return label + " (" + componentKey + ")";
    }
}
