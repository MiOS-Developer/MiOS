import Foundation

/// Strict HTTPS URI and exact-origin validation policy for MiOS Portal on iPhone.
/// Direct 1:1 port of Android PortalUriPolicy.java.
///
/// Security invariants:
/// - Only parsed `https` URIs with non-empty hosts and valid ports (1...65535) are allowed.
/// - Cleartext `http`, unsafe schemes (`javascript`, `file`, `content`, `data`, `blob`,
///   `intent`, `mailto`, `tel`, `about`, etc.), backslashes, control characters, whitespace,
///   protocol-relative `//`, and embedded userinfo credentials (`user:pass@host`) are blocked.
/// - Portal identity is checked strictly by exact normalized (scheme, asciiHost, effectivePort),
///   never by prefix or substring matching.
public enum PortalUriPolicy {
    public enum Decision: String, Equatable, Sendable {
        case allowPortal
        case allowExternalHTTPS
        case blockCleartext
        case blockUnsafeScheme
        case blockEmbeddedCredentials
        case blockInvalid
    }

    public struct Origin: Equatable, Hashable, Sendable, CustomStringConvertible {
        public let scheme: String
        public let host: String
        public let port: Int

        public init(scheme: String, host: String, port: Int) {
            self.scheme = scheme
            self.host = host
            self.port = port
        }

        public var display: String {
            let hostPart = host.contains(":") && !host.hasPrefix("[") ? "[\(host)]" : host
            if (scheme == "https" && port == 443) || (scheme == "http" && port == 80) {
                return "\(scheme)://\(hostPart)"
            }
            return "\(scheme)://\(hostPart):\(port)"
        }

        public var description: String { display }
    }

    public struct Evaluation: Equatable, Sendable {
        public let decision: Decision
        public let normalizedURL: String
        public let origin: Origin?
        public let lookalikeWarning: Bool
        public let reason: String

        public var isAllowed: Bool {
            decision == .allowPortal || decision == .allowExternalHTTPS
        }

        public var isPortal: Bool {
            decision == .allowPortal
        }
    }

    public static func evaluate(_ rawURL: String?, portalOrigin: Origin?) -> Evaluation {
        guard let rawURL else {
            return blocked(.blockInvalid, "", "Empty address.")
        }
        let trimmed = rawURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return blocked(.blockInvalid, "", "Empty address.")
        }
        if containsControlOrWhitespace(trimmed) {
            return blocked(.blockInvalid, trimmed, "Address contains invalid whitespace or control characters.")
        }
        if trimmed.contains("\\") {
            return blocked(.blockInvalid, trimmed, "Address contains disallowed backslash characters.")
        }

        guard let scheme = extractLeadingScheme(trimmed) else {
            return blocked(.blockInvalid, trimmed, "Address must include https:// scheme.")
        }
        if scheme == "http" {
            return blocked(.blockCleartext, trimmed, "Unencrypted HTTP is blocked. Use HTTPS instead.")
        }
        if scheme != "https" {
            return blocked(.blockUnsafeScheme, trimmed, "Blocked scheme: \(scheme):")
        }
        guard trimmed.lowercased().hasPrefix("https://") else {
            return blocked(.blockInvalid, trimmed, "HTTPS URL must start with https://.")
        }

        let afterScheme = String(trimmed.dropFirst(8))
        let endAuthIdx = findAuthorityEnd(afterScheme)
        let rawAuthority = String(afterScheme[..<endAuthIdx])
        guard !rawAuthority.isEmpty else {
            return blocked(.blockInvalid, trimmed, "Missing host name.")
        }
        if rawAuthority.contains("@") {
            return blocked(
                .blockEmbeddedCredentials,
                sanitizeURLForDisplay(trimmed),
                "URLs with embedded username or password are blocked."
            )
        }

        guard let components = URLComponents(string: trimmed) else {
            return blocked(.blockInvalid, trimmed, "Malformed HTTPS address.")
        }
        if components.user != nil || components.password != nil {
            return blocked(
                .blockEmbeddedCredentials,
                sanitizeURLForDisplay(trimmed),
                "URLs with embedded credentials are blocked."
            )
        }
        guard components.scheme?.lowercased() == "https" else {
            return blocked(.blockUnsafeScheme, trimmed, "Only HTTPS addresses are allowed.")
        }
        guard let parsedHost = extractHost(components: components, rawAuthority: rawAuthority),
              !parsedHost.isEmpty else {
            return blocked(.blockInvalid, trimmed, "Invalid or empty host name.")
        }
        guard let asciiHost = normalizeHost(parsedHost) else {
            return blocked(.blockInvalid, trimmed, "Invalid host name encoding.")
        }

        let effectivePort: Int
        if let port = components.port {
            guard port >= 1 && port <= 65535 else {
                return blocked(.blockInvalid, trimmed, "Port number out of range.")
            }
            effectivePort = port
        } else {
            if let explicitPort = parseExplicitPort(rawAuthority: rawAuthority) {
                guard explicitPort >= 1 && explicitPort <= 65535 else {
                    return blocked(.blockInvalid, trimmed, "Port number out of range.")
                }
                effectivePort = explicitPort
            } else {
                effectivePort = 443
            }
        }

        let origin = Origin(scheme: "https", host: asciiHost, port: effectivePort)
        var pathAndMore = String(afterScheme[endAuthIdx...])
        if pathAndMore.isEmpty {
            pathAndMore = "/"
        } else if pathAndMore.hasPrefix("?") || pathAndMore.hasPrefix("#") {
            pathAndMore = "/" + pathAndMore
        }
        let normalized = origin.display + pathAndMore

        if let portalOrigin, origin == portalOrigin {
            return Evaluation(decision: .allowPortal, normalizedURL: normalized, origin: origin, lookalikeWarning: false, reason: "")
        }
        let lookalike = portalOrigin.map { isLookalikeOrigin(candidate: origin, portal: $0) } ?? false
        return Evaluation(
            decision: .allowExternalHTTPS,
            normalizedURL: normalized,
            origin: origin,
            lookalikeWarning: lookalike,
            reason: lookalike ? "Host looks similar to your configured Portal but is a different origin." : ""
        )
    }

    /// Normalize user input typed into the omnibox or Portal home settings.
    /// Prepends `https://` ONLY when no scheme is present; never alters explicit cleartext HTTP or unsafe schemes.
    public static func evaluateUserInput(_ rawInput: String?, portalOrigin: Origin?) -> Evaluation {
        guard let rawInput else {
            return blocked(.blockInvalid, "", "Empty address.")
        }
        var trimmed = rawInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return blocked(.blockInvalid, "", "Empty address.")
        }
        if containsControlOrWhitespace(trimmed) {
            return blocked(.blockInvalid, trimmed, "Address contains invalid whitespace or control characters.")
        }
        let scheme = extractLeadingScheme(trimmed)
        if scheme == nil && !trimmed.hasPrefix("//") {
            trimmed = "https://" + trimmed
        } else if trimmed.hasPrefix("//") {
            return blocked(.blockInvalid, trimmed, "Protocol-relative addresses are not allowed.")
        }
        return evaluate(trimmed, portalOrigin: portalOrigin)
    }

    public static func parsePortalOrigin(_ portalURL: String?) -> Origin? {
        let ev = evaluate(portalURL, portalOrigin: nil)
        return ev.isAllowed ? ev.origin : nil
    }

    public static func isLookalikeOrigin(candidate: Origin, portal: Origin) -> Bool {
        if candidate == portal {
            return false
        }
        let cHost = candidate.host
        let pHost = portal.host
        if cHost == pHost && candidate.port != portal.port {
            return true
        }
        if cHost.hasPrefix("xn--") || cHost.contains(".xn--") {
            return true
        }
        if cHost.contains(pHost) {
            return true
        }
        if let pDot = pHost.firstIndex(of: "."), let cDot = cHost.firstIndex(of: ".") {
            let pLen = pHost.distance(from: pHost.startIndex, to: pDot)
            let cLen = cHost.distance(from: cHost.startIndex, to: cDot)
            if pLen > 2 && cLen > 2 {
                let pLabel = String(pHost[..<pDot])
                let cLabel = String(cHost[..<cDot])
                if pLabel == cLabel && !cHost.hasSuffix("." + pHost) {
                    return true
                }
                let pTail = String(pHost[pDot...])
                let cTail = String(cHost[cDot...])
                if pTail == cTail && levenshtein(pLabel, cLabel) == 1 {
                    return true
                }
            }
        }
        return false
    }

    /// Canonical lowercase authorization/session parameter names matching Android PortalUriPolicy.SENSITIVE_PARAMS.
    public static let sensitiveParams: Set<String> = [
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
        "xsrf",
    ]

    /// Use the validated operator preset only as the default for a fresh profile (matching Android).
    public static func resolveDefaultHome(packagedPreset: String?, fallback: String) -> String {
        let preset = evaluate(packagedPreset, portalOrigin: nil)
        return preset.isAllowed ? preset.normalizedURL : fallback
    }

    /// Strip userinfo and drop sensitive authorization/session query or fragment parameters.
    public static func redactSensitiveParams(_ raw: String?) -> String {
        guard let raw, !raw.isEmpty else { return "" }
        let cleaned = sanitizeURLForDisplay(raw)
        let beforeHash: String
        let fragment: String?
        if let hashIdx = cleaned.firstIndex(of: "#") {
            beforeHash = String(cleaned[..<hashIdx])
            fragment = String(cleaned[cleaned.index(after: hashIdx)...])
        } else {
            beforeHash = cleaned
            fragment = nil
        }

        let base: String
        let query: String?
        if let qIdx = beforeHash.firstIndex(of: "?") {
            base = String(beforeHash[..<qIdx])
            query = String(beforeHash[beforeHash.index(after: qIdx)...])
        } else {
            base = beforeHash
            query = nil
        }

        var out = base
        if let query {
            let kept = filterSensitivePairs(query)
            if !kept.isEmpty {
                out += "?" + kept
            }
        }
        if let fragment {
            if let fqIdx = fragment.firstIndex(of: "?") {
                let fragPath = String(fragment[..<fqIdx])
                let keptFrag = filterSensitivePairs(String(fragment[fragment.index(after: fqIdx)...]))
                if !fragPath.isEmpty || !keptFrag.isEmpty {
                    out += "#" + fragPath
                    if !keptFrag.isEmpty {
                        out += "?" + keptFrag
                    }
                }
            } else if fragment.contains("=") {
                let keptFrag = filterSensitivePairs(fragment)
                if !keptFrag.isEmpty {
                    out += "#" + keptFrag
                }
            } else if !fragment.isEmpty {
                out += "#" + fragment
            }
        }
        return out
    }

    private static func filterSensitivePairs(_ encodedPairs: String) -> String {
        if encodedPairs.isEmpty { return "" }
        var kept: [String] = []
        for rawPart in encodedPairs.split(separator: "&", omittingEmptySubsequences: true) {
            let part = String(rawPart)
            let rawKey: String
            if let eq = part.firstIndex(of: "=") {
                rawKey = String(part[..<eq])
            } else {
                rawKey = part
            }
            let normalizedKey = rawKey.replacingOccurrences(of: "+", with: " ")
            let decodedKey = (normalizedKey.removingPercentEncoding ?? normalizedKey).lowercased()
            if !sensitiveParams.contains(decodedKey) {
                kept.append(part)
            }
        }
        return kept.joined(separator: "&")
    }

    public static func sanitizeURLForDisplay(_ raw: String) -> String {
        guard let schemeRange = raw.range(of: "://") else { return raw }
        let afterScheme = raw[schemeRange.upperBound...]
        let endAuth = findAuthorityEnd(String(afterScheme))
        let authEndIdx = afterScheme.index(afterScheme.startIndex, offsetBy: String(afterScheme)[..<endAuth].count)
        let auth = afterScheme[..<authEndIdx]
        guard let atIdx = auth.lastIndex(of: "@") else { return raw }
        let hostPart = auth[auth.index(after: atIdx)...]
        return String(raw[..<schemeRange.upperBound]) + String(hostPart) + String(afterScheme[authEndIdx...])
    }

    private static func blocked(_ decision: Decision, _ url: String, _ reason: String) -> Evaluation {
        Evaluation(decision: decision, normalizedURL: url, origin: nil, lookalikeWarning: false, reason: reason)
    }

    private static func containsControlOrWhitespace(_ s: String) -> Bool {
        for scalar in s.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                return true
            }
        }
        return false
    }

    private static func extractLeadingScheme(_ s: String) -> String? {
        guard let colon = s.firstIndex(of: ":") else { return nil }
        let before = s[..<colon]
        guard !before.isEmpty else { return nil }
        if before.contains("/") || before.contains("?") || before.contains("#") {
            return nil
        }
        let candidate = before.lowercased()
        let bytes = Array(candidate.utf8)
        guard isASCIILetter(bytes[0]) else { return nil }
        for b in bytes.dropFirst() {
            if !isASCIILetter(b) && !isASCIIDigit(b) && b != UInt8(ascii: "+") && b != UInt8(ascii: "-") && b != UInt8(ascii: ".") {
                return nil
            }
        }
        return candidate
    }

    private static func findAuthorityEnd(_ afterScheme: String) -> String.Index {
        for idx in afterScheme.indices {
            let ch = afterScheme[idx]
            if ch == "/" || ch == "?" || ch == "#" {
                return idx
            }
        }
        return afterScheme.endIndex
    }

    private static func extractHost(components: URLComponents, rawAuthority: String) -> String? {
        if let host = components.host, !host.isEmpty {
            return host
        }
        if rawAuthority.hasPrefix("[") {
            guard let close = rawAuthority.firstIndex(of: "]") else { return nil }
            let inner = rawAuthority[...close]
            return inner.count > 2 ? String(inner) : nil
        }
        if let colon = rawAuthority.firstIndex(of: ":") {
            return String(rawAuthority[..<colon])
        }
        return rawAuthority
    }

    private static func parseExplicitPort(rawAuthority: String) -> Int? {
        if rawAuthority.hasPrefix("[") {
            guard let close = rawAuthority.firstIndex(of: "]") else { return nil }
            let rest = rawAuthority[rawAuthority.index(after: close)...]
            guard rest.hasPrefix(":") else { return nil }
            return Int(rest.dropFirst())
        }
        guard let colon = rawAuthority.firstIndex(of: ":") else { return nil }
        let portStr = rawAuthority[rawAuthority.index(after: colon)...]
        return portStr.isEmpty ? nil : Int(portStr)
    }

    private static func normalizeHost(_ rawHost: String) -> String? {
        var lower = rawHost.lowercased()
        if lower.hasPrefix("[") && lower.hasSuffix("]") {
            let inner = String(lower.dropFirst().dropLast())
            guard !inner.isEmpty, inner.contains(":") else { return nil }
            return inne
        }
        if lower.hasSuffix(".") {
            lower = String(lower.dropLast())
        }
        guard !lower.isEmpty, !lower.hasPrefix("."), !lower.contains(".."), lower.count <= 253 else {
            return nil
        }
        // Reject non-ASCII raw host labels unless punycode-encoded, preventing confusable bypasses
        // across Foundation platforms without ICU dependency differences.
        for scalar in lower.unicodeScalars {
            if !scalar.isASCII {
                return nil
            }
        }
        return lowe
    }

    private static func isASCIILetter(_ b: UInt8) -> Bool {
        (b >= UInt8(ascii: "a") && b <= UInt8(ascii: "z")) || (b >= UInt8(ascii: "A") && b <= UInt8(ascii: "Z"))
    }

    private static func isASCIIDigit(_ b: UInt8) -> Bool {
        b >= UInt8(ascii: "0") && b <= UInt8(ascii: "9")
    }

    private static func levenshtein(_ a: String, _ b: String) -> Int {
        let aChars = Array(a)
        let bChars = Array(b)
        if abs(aChars.count - bChars.count) > 1 { return 2 }
        var dp = Array(repeating: Array(repeating: 0, count: bChars.count + 1), count: aChars.count + 1)
        for i in 0...aChars.count { dp[i][0] = i }
        for j in 0...bChars.count { dp[0][j] = j }
        for i in 1...aChars.count {
            for j in 1...bChars.count {
                let cost = aChars[i - 1] == bChars[j - 1] ? 0 : 1
                dp[i][j] = min(dp[i - 1][j] + 1, min(dp[i][j - 1] + 1, dp[i - 1][j - 1] + cost))
            }
        }
        return dp[aChars.count][bChars.count]
    }
}
