import Foundation

/// Pure-Swift multi-tab state model compatible with Android TabModel.java (`v1|` wire format).
public final class TabModel {
    public static let maxTabs: Int = 20

    public enum ErrorKind: String, Equatable, Sendable {
        case none = "NONE"
        case offline = "OFFLINE"
        case tls = "TLS"
        case cleartext = "CLEARTEXT"
        case blockedScheme = "BLOCKED_SCHEME"
        case credentials = "CREDENTIALS"
        case invalidURL = "INVALID_URL"
        case rendererGone = "RENDERER_GONE"
    }

    public struct Tab: Identifiable, Equatable, Sendable {
        public let id: Int
        public var url: String
        public var title: String
        public var committedOrigin: String
        public var isPortal: Bool
        public var lookalikeWarning: Bool
        public var isLoading: Bool
        public var progress: Int
        public var canGoBack: Bool
        public var canGoForward: Bool
        public var errorKind: ErrorKind
        public var errorTitle: String
        public var errorDetail: String
        public var failedURL: String

        public init(id: Int, url: String, title: String) {
            self.id = id
            self.url = url
            self.title = title.isEmpty ? "New tab" : title
            self.committedOrigin = ""
            self.isPortal = false
            self.lookalikeWarning = false
            self.isLoading = false
            self.progress = 0
            self.canGoBack = false
            self.canGoForward = false
            self.errorKind = .none
            self.errorTitle = ""
            self.errorDetail = ""
            self.failedURL = ""
        }

        public var displayLabel: String {
            let trimmedTitle = title.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedTitle.isEmpty && trimmedTitle != "New tab" {
                return trimmedTitle
            }
            if !committedOrigin.isEmpty {
                return committedOrigin
            }
            return url.isEmpty ? "New tab" : url
        }
    }

    public private(set) var tabs: [Tab] = []
    private var nextId: Int = 1
    public private(set) var activeTabId: Int = -1

    public init() {}

    public var count: Int { tabs.count }

    public var activeTab: Tab? {
        findById(activeTabId)
    }

    public func findById(_ id: Int) -> Tab? {
        tabs.first(where: { $0.id == id })
    }

    @discardableResult
    public func createTab(url: String, title: String = "New tab", select: Bool = true) -> Tab? {
        guard tabs.count < Self.maxTabs else { return nil }
        let tab = Tab(id: nextId, url: url, title: title)
        nextId += 1
        tabs.append(tab)
        if select || activeTabId == -1 {
            activeTabId = tab.id
        }
        return tab
    }

    @discardableResult
    public func selectTab(id: Int) -> Bool {
        guard findById(id) != nil else { return false }
        activeTabId = id
        return true
    }

    @discardableResult
    public func closeTab(id: Int, fallbackHomeURL: String) -> Tab? {
        guard let index = tabs.firstIndex(where: { $0.id == id }) else {
            return activeTab
        }
        tabs.remove(at: index)
        if tabs.isEmpty {
            return createTab(url: fallbackHomeURL, title: "New tab", select: true)
        }
        if activeTabId == id {
            let nextIndex = min(index, tabs.count - 1)
            activeTabId = tabs[nextIndex].id
        }
        return activeTab
    }

    public func updateCommitted(id: Int, url: String?, originDisplay: String, isPortal: Bool, lookalikeWarning: Bool) {
        guard let idx = tabs.firstIndex(where: { $0.id == id }) else { return }
        if let url { tabs[idx].url = url }
        tabs[idx].committedOrigin = originDisplay
        tabs[idx].isPortal = isPortal
        tabs[idx].lookalikeWarning = lookalikeWarning
    }

    public func updateNavigation(
        id: Int,
        title: String? = nil,
        isLoading: Bool? = nil,
        progress: Int? = nil,
        canGoBack: Bool? = nil,
        canGoForward: Bool? = nil
    ) {
        guard let idx = tabs.firstIndex(where: { $0.id == id }) else { return }
        if let title, !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            tabs[idx].title = title
        }
        if let isLoading { tabs[idx].isLoading = isLoading }
        if let progress { tabs[idx].progress = max(0, min(100, progress)) }
        if let canGoBack { tabs[idx].canGoBack = canGoBack }
        if let canGoForward { tabs[idx].canGoForward = canGoForward }
    }

    public func updateError(id: Int, kind: ErrorKind, title: String, detail: String, failedURL: String) {
        guard let idx = tabs.firstIndex(where: { $0.id == id }) else { return }
        tabs[idx].errorKind = kind
        tabs[idx].errorTitle = title
        tabs[idx].errorDetail = detail
        tabs[idx].failedURL = failedURL
        tabs[idx].isLoading = false
    }

    public func clearError(id: Int) {
        updateError(id: id, kind: .none, title: "", detail: "", failedURL: "")
    }

    /// Wire-compatible serialization with Android TabModel.serialize() (`v1|nextId|activeId`).
    public func serialize() -> String {
        var out = "v1|\(nextId)|\(activeTabId)\n"
        for t in tabs {
            out += "\(t.id)|\(Self.esc(t.url))|\(Self.esc(t.title))|\(Self.esc(t.committedOrigin))|"
            out += "\(t.isPortal ? "1" : "0")|\(t.lookalikeWarning ? "1" : "0")|\(t.errorKind.rawValue)|"
            out += "\(Self.esc(t.errorTitle))|\(Self.esc(t.errorDetail))|\(Self.esc(t.failedURL))\n"
        }
        return out
    }

    public static func deserialize(_ data: String?, fallbackHomeURL: String) -> TabModel {
        let model = TabModel()
        guard let data, !data.isEmpty else {
            model.createTab(url: fallbackHomeURL, title: "New tab", select: true)
            return model
        }
        let lines = data.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        guard let first = lines.first, first.hasPrefix("v1|") else {
            model.createTab(url: fallbackHomeURL, title: "New tab", select: true)
            return model
        }
        let header = first.split(separator: "|", omittingEmptySubsequences: false).map(String.init)
        guard header.count >= 3,
              let savedNextId = Int(header[1]),
              let savedActiveId = Int(header[2]) else {
            model.createTab(url: fallbackHomeURL, title: "New tab", select: true)
            return model
        }
        var maxId = 0
        for line in lines.dropFirst() {
            if model.tabs.count >= maxTabs { break }
            if line.isEmpty { continue }
            let parts = line.split(separator: "|", omittingEmptySubsequences: false).map(String.init)
            guard parts.count >= 10, let id = Int(parts[0]) else { continue }
            var tab = Tab(id: id, url: unesc(parts[1]), title: unesc(parts[2]))
            tab.committedOrigin = unesc(parts[3])
            tab.isPortal = (parts[4] == "1")
            tab.lookalikeWarning = (parts[5] == "1")
            tab.errorKind = ErrorKind(rawValue: parts[6]) ?? .none
            tab.errorTitle = unesc(parts[7])
            tab.errorDetail = unesc(parts[8])
            tab.failedURL = unesc(parts[9])
            model.tabs.append(tab)
            if id > maxId { maxId = id }
        }
        model.nextId = max(savedNextId, maxId + 1)
        if !model.tabs.isEmpty {
            model.activeTabId = model.findById(savedActiveId) != nil ? savedActiveId : model.tabs[0].id
        } else {
            model.createTab(url: fallbackHomeURL, title: "New tab", select: true)
        }
        return model
    }

    private static func esc(_ s: String) -> String {
        var out = ""
        out.reserveCapacity(s.count)
        for ch in s {
            if ch == "\\" { out.append("\\\\") }
            else if ch == "|" { out.append("\\p") }
            else if ch == "\n" { out.append("\\n") }
            else if ch == "\r" { out.append("\\r") }
            else { out.append(ch) }
        }
        return out
    }

    private static func unesc(_ s: String) -> String {
        var out = ""
        out.reserveCapacity(s.count)
        var i = s.startIndex
        while i < s.endIndex {
            let ch = s[i]
            if ch == "\\" {
                let next = s.index(after: i)
                if next < s.endIndex {
                    let n = s[next]
                    if n == "\\" { out.append("\\") }
                    else if n == "p" { out.append("|") }
                    else if n == "n" { out.append("\n") }
                    else if n == "r" { out.append("\r") }
                    else { out.append(n) }
                    i = s.index(after: next)
                    continue
                }
            }
            out.append(ch)
            i = s.index(after: i)
        }
        return out
    }
}
