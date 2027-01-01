package io.mios.portal;

import java.net.IDN;
import java.net.URI;
import java.net.URISyntaxException;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.Locale;
import java.util.Objects;
import java.util.Set;

/**
 * Strict HTTPS URI and exact-origin validation policy for the MiOS Portal browser.
 * Pure Java so all rules are thoroughly tested on the JVM as well as on Android.
 *
 * Security invariants:
 * - Only parsed {@code https} URIs with non-empty hosts and valid ports are allowed.
 * - Cleartext {@code http}, unsafe schemes ({@code javascript}, {@code file},
 *   {@code content}, {@code data}, {@code blob}, {@code intent}, {@code mailto},
 *   {@code tel}, etc.), backslashes, control characters, whitespace, and embedded
 *   userinfo credentials ({@code user:pass@host}) are blocked.
 * - Portal identity is checked strictly by exact normalized (scheme, asciiHost, effectivePort)
 *   never by string prefix or substring matching.
 */
public final class PortalUriPolicy {

    public enum Decision {
        ALLOW_PORTAL,
        ALLOW_EXTERNAL_HTTPS,
        BLOCK_CLEARTEXT,
        BLOCK_UNSAFE_SCHEME,
        BLOCK_EMBEDDED_CREDENTIALS,
        BLOCK_INVALID
    }

    public static final class Origin {
        public final String scheme;
        public final String host;
        public final int port;

        public Origin(String scheme, String host, int port) {
            this.scheme = scheme;
            this.host = host;
            this.port = port;
        }

        public String display() {
            String hostPart = host.contains(":") && !host.startsWith("[") ? "[" + host + "]" : host;
            if (("https".equals(scheme) && port == 443) || ("http".equals(scheme) && port == 80)) {
                return scheme + "://" + hostPart;
            }
            return scheme + "://" + hostPart + ":" + port;
        }

        @Override
        public boolean equals(Object o) {
            if (this == o) return true;
            if (!(o instanceof Origin)) return false;
            Origin other = (Origin) o;
            return port == other.port && scheme.equals(other.scheme) && host.equals(other.host);
        }

        @Override
        public int hashCode() {
            return Objects.hash(scheme, host, port);
        }

        @Override
        public String toString() {
            return display();
        }
    }

    public static final class Evaluation {
        public final Decision decision;
        public final String normalizedUrl;
        public final Origin origin;
        public final boolean lookalikeWarning;
        public final String reason;

        Evaluation(Decision decision, String normalizedUrl, Origin origin, boolean lookalikeWarning, String reason) {
            this.decision = decision;
            this.normalizedUrl = normalizedUrl;
            this.origin = origin;
            this.lookalikeWarning = lookalikeWarning;
            this.reason = reason;
        }

        public boolean isAllowed() {
            return decision == Decision.ALLOW_PORTAL || decision == Decision.ALLOW_EXTERNAL_HTTPS;
        }

        public boolean isPortal() {
            return decision == Decision.ALLOW_PORTAL;
        }
    }

    private PortalUriPolicy() {
    }

    /**
     * Evaluate a raw URL (from navigation, redirect, intent, or stored config) against
     * the configured Portal origin.
     */
    public static Evaluation evaluate(String rawUrl, Origin portalOrigin) {
        if (rawUrl == null) {
            return blocked(Decision.BLOCK_INVALID, "", "Empty address.");
        }
        String trimmed = rawUrl.trim();
        if (trimmed.isEmpty()) {
            return blocked(Decision.BLOCK_INVALID, "", "Empty address.");
        }
        if (containsControlOrWhitespace(trimmed)) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Address contains invalid whitespace or control characters.");
        }
        if (trimmed.indexOf('\\') >= 0) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Address contains disallowed backslash characters.");
        }

        String scheme = extractLeadingScheme(trimmed);
        if (scheme == null) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Address must include https:// scheme.");
        }
        if ("http".equals(scheme)) {
            return blocked(Decision.BLOCK_CLEARTEXT, trimmed, "Unencrypted HTTP is blocked. Use HTTPS instead.");
        }
        if (!"https".equals(scheme)) {
            return blocked(Decision.BLOCK_UNSAFE_SCHEME, trimmed, "Blocked scheme: " + scheme + ":");
        }

        // Check raw authority for '@' before Java URI normalization can hide userinfo.
        int authorityStart = scheme.length() + 3; // after "https://"
        if (!trimmed.regionMatches(true, 0, "https://", 0, 8)) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "HTTPS URL must start with https://.");
        }
        String rest = trimmed.substring(authorityStart);
        int endAuth = findAuthorityEnd(rest);
        String rawAuthority = rest.substring(0, endAuth);
        if (rawAuthority.isEmpty()) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Missing host name.");
        }
        if (rawAuthority.indexOf('@') >= 0) {
            return blocked(Decision.BLOCK_EMBEDDED_CREDENTIALS, sanitizeUrlForDisplay(trimmed),
                    "URLs with embedded username or password are blocked.");
        }

        URI uri;
        try {
            uri = new URI(trimmed);
        } catch (URISyntaxException e) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Malformed HTTPS address.");
        }

        if (uri.getRawUserInfo() != null) {
            return blocked(Decision.BLOCK_EMBEDDED_CREDENTIALS, sanitizeUrlForDisplay(trimmed),
                    "URLs with embedded credentials are blocked.");
        }

        String uriScheme = uri.getScheme() == null ? "" : uri.getScheme().toLowerCase(Locale.ROOT);
        if (!"https".equals(uriScheme)) {
            return blocked(Decision.BLOCK_UNSAFE_SCHEME, trimmed, "Only HTTPS addresses are allowed.");
        }

        String parsedHost = extractHost(uri, rawAuthority);
        if (parsedHost == null || parsedHost.isEmpty()) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Invalid or empty host name.");
        }

        String asciiHost;
        try {
            asciiHost = normalizeHost(parsedHost);
        } catch (IllegalArgumentException e) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Invalid host name encoding.");
        }

        int rawPort = uri.getPort();
        if (rawPort == 0 || rawPort > 65535 || rawPort < -1) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Port number out of range.");
        }
        int effectivePort = rawPort == -1 ? 443 : rawPort;

        Origin origin = new Origin("https", asciiHost, effectivePort);
        String pathAndMore = rest.substring(endAuth);
        if (pathAndMore.isEmpty()) {
            pathAndMore = "/";
        } else if (pathAndMore.startsWith("?") || pathAndMore.startsWith("#")) {
            pathAndMore = "/" + pathAndMore;
        }
        String normalized = origin.display() + pathAndMore;

        if (portalOrigin != null && origin.equals(portalOrigin)) {
            return new Evaluation(Decision.ALLOW_PORTAL, normalized, origin, false, "");
        }
        boolean lookalike = portalOrigin != null && isLookalikeOrigin(origin, portalOrigin);
        return new Evaluation(Decision.ALLOW_EXTERNAL_HTTPS, normalized, origin, lookalike,
                lookalike ? "Host looks similar to your configured Portal but is a different origin." : "");
    }

    /**
     * Normalize user input typed into the address bar or Portal home settings.
     * Prepends {@code https://} ONLY when no scheme is present; never alters explicit
     * {@code http://} or unsafe schemes.
     */
    public static Evaluation evaluateUserInput(String rawInput, Origin portalOrigin) {
        if (rawInput == null) {
            return blocked(Decision.BLOCK_INVALID, "", "Empty address.");
        }
        String trimmed = rawInput.trim();
        if (trimmed.isEmpty()) {
            return blocked(Decision.BLOCK_INVALID, "", "Empty address.");
        }
        if (containsControlOrWhitespace(trimmed)) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Address contains invalid whitespace or control characters.");
        }
        String scheme = extractLeadingScheme(trimmed);
        if (scheme == null && !trimmed.startsWith("//")) {
            // Bare hostname or host/path -> upgrade to explicit HTTPS.
            trimmed = "https://" + trimmed;
        } else if (trimmed.startsWith("//")) {
            return blocked(Decision.BLOCK_INVALID, trimmed, "Protocol-relative addresses are not allowed.");
        }
        return evaluate(trimmed, portalOrigin);
    }

    /** Parse a configured Portal home URL into an Origin, or null if invalid/non-HTTPS. */
    /** Use the validated operator build preset only as the default for a fresh profile. */
    static String resolveDefaultHome(String packagedPreset, String fallback) {
        Evaluation preset = evaluate(packagedPreset, null);
        return preset.isAllowed() ? preset.normalizedUrl : fallback;
    }

    public static Origin parsePortalOrigin(String portalUrl) {
        Evaluation ev = evaluate(portalUrl, null);
        return ev.isAllowed() ? ev.origin : null;
    }

    /**
     * Detect lookalike origins (prefix/suffix/substring host tricks, punycode confusables,
     * or same host on an unexpected port).
     */
    public static boolean isLookalikeOrigin(Origin candidate, Origin portal) {
        if (candidate == null || portal == null || candidate.equals(portal)) {
            return false;
        }
        String cHost = candidate.host;
        String pHost = portal.host;
        if (cHost.equals(pHost) && candidate.port != portal.port) {
            return true;
        }
        if (cHost.startsWith("xn--") || cHost.contains(".xn--")) {
            return true;
        }
        // Suffix/prefix spoofing: mios.example.ts.net.evil.com or evil-mios.example.ts.net
        if (cHost.contains(pHost)) {
            return true;
        }
        // First-label match on a different domain (e.g. mios.evil.com vs mios.example.ts.net)
        int pDot = pHost.indexOf('.');
        int cDot = cHost.indexOf('.');
        if (pDot > 2 && cDot > 2) {
            String pLabel = pHost.substring(0, pDot);
            String cLabel = cHost.substring(0, cDot);
            if (pLabel.equals(cLabel) && !cHost.endsWith("." + pHost)) {
                return true;
            }
            // Single-char edit or homoglyph-like length with same domain suffix
            String pTail = pHost.substring(pDot);
            String cTail = cHost.substring(cDot);
            if (pTail.equals(cTail) && levenshtein(pLabel, cLabel) == 1) {
                return true;
            }
        }
        return false;
    }

    /** Canonical lowercase authorization/session parameter names redacted from saved history and displays. */
    static final Set<String> SENSITIVE_PARAMS = Collections.unmodifiableSet(new HashSet<>(Arrays.asList(
            "access_token",
            "api_key",
            "apikey",
            "auth",
            "authorization",
            "client_secret",
            "code",
            "code_verifier",
            "csrf",
            "csrf_token",
            "id_token",
            "key",
            "nonce",
            "otp",
            "passwd",
            "password",
            "refresh_token",
            "secret",
            "session",
            "session_id",
            "sessionid",
            "sid",
            "sig",
            "signature",
            "state",
            "ticket",
            "token",
            "x-amz-credential",
            "x-amz-security-token",
            "x-amz-signature",
            "xsrf"
    )));

    /**
     * Strip userinfo and drop sensitive authorization/session query or fragment parameters
     * before storing URLs in history or displaying them.
     */
    public static String redactSensitiveParams(String raw) {
        if (raw == null || raw.isEmpty()) return "";
        String cleaned = sanitizeUrlForDisplay(raw);
        int hashIdx = cleaned.indexOf('#');
        String beforeHash = hashIdx >= 0 ? cleaned.substring(0, hashIdx) : cleaned;
        String fragment = hashIdx >= 0 ? cleaned.substring(hashIdx + 1) : null;

        int qIdx = beforeHash.indexOf('?');
        String base = qIdx >= 0 ? beforeHash.substring(0, qIdx) : beforeHash;
        String query = qIdx >= 0 ? beforeHash.substring(qIdx + 1) : null;

        StringBuilder out = new StringBuilder(base);
        if (query != null) {
            String kept = filterSensitivePairs(query);
            if (!kept.isEmpty()) {
                out.append('?').append(kept);
            }
        }
        if (fragment != null) {
            int fqIdx = fragment.indexOf('?');
            if (fqIdx >= 0) {
                String fragPath = fragment.substring(0, fqIdx);
                String keptFrag = filterSensitivePairs(fragment.substring(fqIdx + 1));
                if (!fragPath.isEmpty() || !keptFrag.isEmpty()) {
                    out.append('#').append(fragPath);
                    if (!keptFrag.isEmpty()) {
                        out.append('?').append(keptFrag);
                    }
                }
            } else if (fragment.indexOf('=') >= 0) {
                String keptFrag = filterSensitivePairs(fragment);
                if (!keptFrag.isEmpty()) {
                    out.append('#').append(keptFrag);
                }
            } else if (!fragment.isEmpty()) {
                out.append('#').append(fragment);
            }
        }
        return out.toString();
    }

    private static String filterSensitivePairs(String encodedPairs) {
        if (encodedPairs.isEmpty()) return "";
        StringBuilder kept = new StringBuilder();
        int start = 0;
        while (start <= encodedPairs.length()) {
            int amp = encodedPairs.indexOf('&', start);
            String part = amp >= 0 ? encodedPairs.substring(start, amp) : encodedPairs.substring(start);
            if (!part.isEmpty()) {
                int eq = part.indexOf('=');
                String rawKey = eq >= 0 ? part.substring(0, eq) : part;
                String decodedKey = decodeParamComponent(rawKey).toLowerCase(Locale.ROOT);
                if (!SENSITIVE_PARAMS.contains(decodedKey)) {
                    if (kept.length() > 0) kept.append('&');
                    kept.append(part);
                }
            }
            if (amp < 0) break;
            start = amp + 1;
        }
        return kept.toString();
    }

    private static String decodeParamComponent(String s) {
        if (s.indexOf('%') < 0 && s.indexOf('+') < 0) return s;
        byte[] out = new byte[s.length()];
        int pos = 0;
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '+') {
                out[pos++] = (byte) ' ';
            } else if (c == '%' && i + 2 < s.length()) {
                int hi = Character.digit(s.charAt(i + 1), 16);
                int lo = Character.digit(s.charAt(i + 2), 16);
                if (hi >= 0 && lo >= 0) {
                    out[pos++] = (byte) ((hi << 4) | lo);
                    i += 2;
                } else {
                    out[pos++] = (byte) c;
                }
            } else if (c < 0x80) {
                out[pos++] = (byte) c;
            } else {
                byte[] utf = String.valueOf(c).getBytes(StandardCharsets.UTF_8);
                if (pos + utf.length > out.length) {
                    out = Arrays.copyOf(out, Math.max(out.length * 2, pos + utf.length));
                }
                System.arraycopy(utf, 0, out, pos, utf.length);
                pos += utf.length;
            }
        }
        return new String(out, 0, pos, StandardCharsets.UTF_8);
    }

    /** Safe display string stripped of userinfo if a blocked URL contained credentials. */
    public static String sanitizeUrlForDisplay(String raw) {
        if (raw == null) return "";
        int schemeIdx = raw.indexOf("://");
        if (schemeIdx < 0) return raw;
        int authStart = schemeIdx + 3;
        int authEnd = findAuthorityEnd(raw.substring(authStart));
        String auth = raw.substring(authStart, authStart + authEnd);
        int at = auth.lastIndexOf('@');
        if (at < 0) return raw;
        return raw.substring(0, authStart) + auth.substring(at + 1) + raw.substring(authStart + authEnd);
    }

    private static Evaluation blocked(Decision decision, String url, String reason) {
        return new Evaluation(decision, url, null, false, reason);
    }

    private static boolean containsControlOrWhitespace(String s) {
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c <= 0x20 || c == 0x7F) {
                return true;
            }
        }
        return false;
    }

    private static String extractLeadingScheme(String s) {
        int colon = s.indexOf(':');
        if (colon <= 0) return null;
        int slash = s.indexOf('/');
        if (slash >= 0 && slash < colon) return null;
        int q = s.indexOf('?');
        if (q >= 0 && q < colon) return null;
        int h = s.indexOf('#');
        if (h >= 0 && h < colon) return null;
        String candidate = s.substring(0, colon).toLowerCase(Locale.ROOT);
        if (!isAsciiLetter(candidate.charAt(0))) return null;
        for (int i = 1; i < candidate.length(); i++) {
            char c = candidate.charAt(i);
            if (!isAsciiLetter(c) && !isAsciiDigit(c) && c != '+' && c != '-' && c != '.') {
                return null;
            }
        }
        return candidate;
    }

    private static int findAuthorityEnd(String afterScheme) {
        for (int i = 0; i < afterScheme.length(); i++) {
            char c = afterScheme.charAt(i);
            if (c == '/' || c == '?' || c == '#') {
                return i;
            }
        }
        return afterScheme.length();
    }

    private static String extractHost(URI uri, String rawAuthority) {
        String host = uri.getHost();
        if (host != null && !host.isEmpty()) {
            return host;
        }
        // Handle hosts with underscores (rare) or IPv6 literals cleanly
        if (rawAuthority.startsWith("[")) {
            int close = rawAuthority.indexOf(']');
            return close > 1 ? rawAuthority.substring(0, close + 1) : null;
        }
        int colon = rawAuthority.indexOf(':');
        return colon >= 0 ? rawAuthority.substring(0, colon) : rawAuthority;
    }

    private static String normalizeHost(String rawHost) {
        String lower = rawHost.toLowerCase(Locale.ROOT);
        if (lower.startsWith("[") && lower.endsWith("]")) {
            // IPv6 literal
            String inner = lower.substring(1, lower.length() - 1);
            if (inner.isEmpty() || !inner.contains(":")) {
                throw new IllegalArgumentException("Invalid IPv6 literal");
            }
            return inner;
        }
        if (lower.endsWith(".")) {
            lower = lower.substring(0, lower.length() - 1);
        }
        if (lower.isEmpty() || lower.startsWith(".") || lower.contains("..")) {
            throw new IllegalArgumentException("Empty label in host");
        }
        String ascii = IDN.toASCII(lower, IDN.ALLOW_UNASSIGNED).toLowerCase(Locale.ROOT);
        if (ascii.isEmpty() || ascii.length() > 253) {
            throw new IllegalArgumentException("Host length invalid");
        }
        return ascii;
    }

    private static boolean isAsciiLetter(char c) {
        return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z');
    }

    private static boolean isAsciiDigit(char c) {
        return c >= '0' && c <= '9';
    }

    private static int levenshtein(String a, String b) {
        if (Math.abs(a.length() - b.length()) > 1) return 2;
        int[][] dp = new int[a.length() + 1][b.length() + 1];
        for (int i = 0; i <= a.length(); i++) dp[i][0] = i;
        for (int j = 0; j <= b.length(); j++) dp[0][j] = j;
        for (int i = 1; i <= a.length(); i++) {
            for (int j = 1; j <= b.length(); j++) {
                int cost = a.charAt(i - 1) == b.charAt(j - 1) ? 0 : 1;
                dp[i][j] = Math.min(Math.min(dp[i - 1][j] + 1, dp[i][j - 1] + 1), dp[i - 1][j - 1] + cost);
            }
        }
        return dp[a.length()][b.length()];
    }
}
