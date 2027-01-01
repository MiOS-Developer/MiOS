import Foundation

/// Minimal key-value backing store so PortalPreferences runs identically in unit tests and iOS UserDefaults.
public protocol PortalKeyValueStore: AnyObject {
    func string(forKey key: String) -> String?
    func bool(forKey key: String) -> Bool
    func set(_ value: String?, forKey key: String)
    func set(_ value: Bool, forKey key: String)
    func removeObject(forKey key: String)
}

public final class UserDefaultsPortalStore: PortalKeyValueStore {
    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public func string(forKey key: String) -> String? { defaults.string(forKey: key) }
    public func bool(forKey key: String) -> Bool { defaults.bool(forKey: key) }
    public func set(_ value: String?, forKey key: String) {
        if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
    }
    public func set(_ value: Bool, forKey key: String) { defaults.set(value, forKey: key) }
    public func removeObject(forKey key: String) { defaults.removeObject(forKey: key) }
}

/// Local preference storage for user-configured Portal HTTPS home URL and appearance mode.
/// Stores NO credentials, NO session tokens, and NO auth headers.
public final class PortalPreferences {
    private static let keyPortalURL = "mios_portal_home_url"
    private static let keyThemeMode = "mios_theme_mode"
    private static let keyReducedTransparency = "mios_reduced_transparency"
    private static let keyBookmarks = "mios_portal_bookmarks"
    private static let keyHistory = "mios_portal_history"
    private static let keyTabs = "mios_portal_tabs"
    private static let maxBookmarks = 24
    private static let maxHistory = 24

    private let store: PortalKeyValueStore
    public let defaultPortalURL: String

    public init(
        store: PortalKeyValueStore = UserDefaultsPortalStore(),
        defaultPortalURL: String = MiOSBrandGenerated.defaultPortalURL
    ) {
        self.store = store
        self.defaultPortalURL = defaultPortalURL
    }

    public var portalHomeURL: String {
        guard let stored = store.string(forKey: Self.keyPortalURL) else {
            return defaultPortalURL
        }
        let ev = PortalUriPolicy.evaluate(stored, portalOrigin: nil)
        return ev.isAllowed ? ev.normalizedURL : defaultPortalURL
    }

    @discardableResult
    public func setPortalHomeURL(_ rawInput: String) -> Bool {
        let ev = PortalUriPolicy.evaluateUserInput(rawInput, portalOrigin: nil)
        guard ev.isAllowed else { return false }
        store.set(ev.normalizedURL, forKey: Self.keyPortalURL)
        return true
    }

    public var portalOrigin: PortalUriPolicy.Origin? {
        PortalUriPolicy.parsePortalOrigin(portalHomeURL)
    }

    public var themeMode: MiOSThemeMode {
        get {
            guard let raw = store.string(forKey: Self.keyThemeMode),
                  let mode = MiOSThemeMode(rawValue: raw) else {
                return .system
            }
            return mode
        }
        set {
            store.set(newValue.rawValue, forKey: Self.keyThemeMode)
        }
    }

    public var isReducedTransparency: Bool {
        get { store.bool(forKey: Self.keyReducedTransparency) }
        set { store.set(newValue, forKey: Self.keyReducedTransparency) }
    }

    public var savedTabsPayload: String? {
        get { store.string(forKey: Self.keyTabs) }
        set { store.set(newValue, forKey: Self.keyTabs) }
    }

    public var bookmarks: [String] {
        guard let raw = store.string(forKey: Self.keyBookmarks), !raw.isEmpty else { return [] }
        var out: [String] = []
        for line in raw.split(separator: "\n") {
            let ev = PortalUriPolicy.evaluate(String(line), portalOrigin: nil)
            if ev.isAllowed && !out.contains(ev.normalizedURL) {
                out.append(ev.normalizedURL)
            }
        }
        return out
    }

    public func isBookmarked(_ rawURL: String) -> Bool {
        let ev = PortalUriPolicy.evaluate(rawURL, portalOrigin: nil)
        return ev.isAllowed && bookmarks.contains(ev.normalizedURL)
    }

    @discardableResult
    public func toggleBookmark(_ rawURL: String) -> Bool {
        let ev = PortalUriPolicy.evaluate(rawURL, portalOrigin: nil)
        guard ev.isAllowed else { return false }
        var list = bookmarks
        let added: Bool
        if let idx = list.firstIndex(of: ev.normalizedURL) {
            list.remove(at: idx)
            added = false
        } else {
            while list.count >= Self.maxBookmarks {
                list.removeLast()
            }
            list.insert(ev.normalizedURL, at: 0)
            added = true
        }
        store.set(list.joined(separator: "\n"), forKey: Self.keyBookmarks)
        return added
    }

    public func clearBookmarks() {
        store.removeObject(forKey: Self.keyBookmarks)
    }

    public var history: [String] {
        guard let raw = store.string(forKey: Self.keyHistory), !raw.isEmpty else { return [] }
        var out: [String] = []
        for line in raw.split(separator: "\n") {
            let ev = PortalUriPolicy.evaluate(String(line), portalOrigin: nil)
            if ev.isAllowed {
                let safeURL = PortalUriPolicy.redactSensitiveParams(ev.normalizedURL)
                if !out.contains(safeURL) {
                    out.append(safeURL)
                }
            }
        }
        return out
    }

    public func recordHistory(_ rawURL: String) {
        let ev = PortalUriPolicy.evaluate(rawURL, portalOrigin: nil)
        guard ev.isAllowed else { return }
        let safeURL = PortalUriPolicy.redactSensitiveParams(ev.normalizedURL)
        var list = history
        list.removeAll(where: { $0 == safeURL })
        list.insert(safeURL, at: 0)
        while list.count > Self.maxHistory {
            list.removeLast()
        }
        store.set(list.joined(separator: "\n"), forKey: Self.keyHistory)
    }

    public func clearHistory() {
        store.removeObject(forKey: Self.keyHistory)
    }
}
