import Foundation
import MiOSPortalCore
import SwiftUI
import UIKit
import WebKit

enum PortalSheet: Equatable {
    case none
    case omnibox
    case tabs
    case tools
    case settings
}

/// Coordinates multi-tab state, hardened WKWebView sessions, SSOT theme tokens,
/// floating glass sheets, and throttled backdrop snapshots for Metal refraction.
@MainActo
final class PortalBrowserController: ObservableObject {
    let prefs: PortalPreferences
    let tabModel: TabModel

    @Published private(set) var tabs: [TabModel.Tab] = []
    @Published private(set) var activeTabId: Int = -1
    @Published private(set) var tokens: MiOSThemeTokens
    @Published var activeSheet: PortalSheet = .none
    @Published var themeMode: MiOSThemeMode
    @Published var reducedTransparency: Bool
    @Published var backdropImage: UIImage?
    @Published var statusBanner: String?

    private var sessions: [Int: PortalWebViewSession] = [:]
    private var systemIsDark: Bool = false
    private var screenScale: Double = 3.0
    private var snapshotTask: Task<Void, Never>?

    init(prefs: PortalPreferences = PortalPreferences()) {
        self.prefs = prefs
        self.themeMode = prefs.themeMode
        self.reducedTransparency = prefs.isReducedTransparency
        self.tokens = MiOSThemeTokens.resolve(
            mode: prefs.themeMode,
            systemIsDark: false,
            reducedTransparency: prefs.isReducedTransparency,
            scale: 3.0
        )
        self.tabModel = TabModel.deserialize(prefs.savedTabsPayload, fallbackHomeURL: prefs.portalHomeURL)
        syncPublished()
    }

    var activeTab: TabModel.Tab? {
        tabModel.activeTab
    }

    var activeSession: PortalWebViewSession? {
        guard let active = activeTab else { return nil }
        return ensureSession(for: active)
    }

    func updateEnvironment(systemIsDark: Bool, scale: Double) {
        self.systemIsDark = systemIsDark
        self.screenScale = max(1.0, scale)
        refreshTokens()
    }

    func refreshTokens() {
        let next = MiOSThemeTokens.resolve(
            mode: themeMode,
            systemIsDark: systemIsDark,
            reducedTransparency: reducedTransparency,
            scale: screenScale
        )
        tokens = next
        for session in sessions.values {
            session.applyTheme(next)
        }
    }

    func setThemeMode(_ mode: MiOSThemeMode) {
        themeMode = mode
        prefs.themeMode = mode
        refreshTokens()
    }

    func setReducedTransparency(_ reduced: Bool) {
        reducedTransparency = reduced
        prefs.isReducedTransparency = reduced
        refreshTokens()
        if !reduced, let id = activeTab?.id {
            scheduleBackdropCapture(for: id)
        }
    }

    @discardableResult
    func savePortalHomeURL(_ rawInput: String) -> Bool {
        let ok = prefs.setPortalHomeURL(rawInput)
        if ok {
            statusBanner = "Portal home saved."
            if activeTab != nil {
                navigateActive(to: prefs.portalHomeURL, userTyped: false)
            }
        }
        return ok
    }

    func clearWebData() {
        let types = WKWebsiteDataStore.allWebsiteDataTypes()
        WKWebsiteDataStore.default().removeData(ofTypes: types, modifiedSince: .distantPast) { [weak self] in
            Task { @MainActor in
                self?.statusBanner = "Cookies and cached web storage were cleared."
            }
        }
    }

    func openSheet(_ sheet: PortalSheet) {
        withAnimation(.easeInOut(duration: PortalLayoutSpec.panelTransitionSeconds)) {
            activeSheet = (activeSheet == sheet) ? .none : sheet
        }
        if let id = activeTab?.id {
            scheduleBackdropCapture(for: id)
        }
    }

    func closeSheets() {
        withAnimation(.easeInOut(duration: PortalLayoutSpec.panelTransitionSeconds)) {
            activeSheet = .none
        }
    }

    func handleIncomingURL(_ url: URL) {
        let ev = PortalUriPolicy.evaluate(url.absoluteString, portalOrigin: prefs.portalOrigin)
        if ev.isAllowed {
            if let tab = tabModel.createTab(url: ev.normalizedURL, title: "New tab", select: true) {
                syncPublished()
                _ = ensureSession(for: tab)
                persistTabs()
            }
        } else if let active = activeTab {
            recordPolicyBlock(tabId: active.id, evaluation: ev)
        }
    }

    func newTab(url: String? = nil) {
        let target = url ?? prefs.portalHomeURL
        if let tab = tabModel.createTab(url: target, title: "New tab", select: true) {
            syncPublished()
            _ = ensureSession(for: tab)
            persistTabs()
            closeSheets()
        }
    }

    func selectTab(id: Int) {
        if tabModel.selectTab(id: id) {
            syncPublished()
            if let active = activeTab {
                _ = ensureSession(for: active)
                scheduleBackdropCapture(for: active.id)
            }
            persistTabs()
            closeSheets()
        }
    }

    func closeTab(id: Int) {
        sessions.removeValue(forKey: id)
        _ = tabModel.closeTab(id: id, fallbackHomeURL: prefs.portalHomeURL)
        syncPublished()
        if let active = activeTab {
            _ = ensureSession(for: active)
        }
        persistTabs()
    }

    func navigateActive(to rawInput: String, userTyped: Bool) {
        guard let tab = activeTab else { return }
        let session = ensureSession(for: tab)
        session.loadValidated(rawURL: rawInput, userTyped: userTyped)
        persistTabs()
    }

    func goBack() {
        activeSession?.webView.goBack()
    }

    func goForward() {
        activeSession?.webView.goForward()
    }

    func reloadOrStop() {
        guard let tab = activeTab, let session = activeSession else { return }
        if tab.isLoading {
            session.webView.stopLoading()
        } else if tab.errorKind != .none && !tab.failedURL.isEmpty {
            session.loadValidated(rawURL: tab.failedURL, userTyped: false)
        } else {
            session.webView.reload()
        }
    }

    func retryActiveTab() {
        guard let tab = activeTab else { return }
        let target = tab.failedURL.isEmpty ? tab.url : tab.failedURL
        navigateActive(to: target, userTyped: false)
    }

    func openPortalHome() {
        navigateActive(to: prefs.portalHomeURL, userTyped: false)
        closeSheets()
    }

    func openAIChat() {
        let base = prefs.portalHomeURL.hasSuffix("/") ? prefs.portalHomeURL : prefs.portalHomeURL + "/"
        navigateActive(to: base + "?panel=chat", userTyped: false)
        closeSheets()
    }

    func toggleBookmarkCurrent() {
        guard let url = activeTab?.url, !url.isEmpty else { return }
        _ = prefs.toggleBookmark(url)
        objectWillChange.send()
    }

    func updateCommitted(tabId: Int, evaluation ev: PortalUriPolicy.Evaluation) {
        tabModel.updateCommitted(
            id: tabId,
            url: ev.normalizedURL,
            originDisplay: ev.origin?.display ?? "",
            isPortal: ev.isPortal,
            lookalikeWarning: ev.lookalikeWarning
        )
        syncPublished()
        persistTabs()
    }

    func updateNavigation(
        tabId: Int,
        title: String? = nil,
        isLoading: Bool? = nil,
        progress: Int? = nil,
        canGoBack: Bool? = nil,
        canGoForward: Bool? = nil
    ) {
        tabModel.updateNavigation(
            id: tabId,
            title: title,
            isLoading: isLoading,
            progress: progress,
            canGoBack: canGoBack,
            canGoForward: canGoForward
        )
        syncPublished()
    }

    func recordPolicyBlock(tabId: Int, evaluation ev: PortalUriPolicy.Evaluation) {
        let kind: TabModel.ErrorKind
        let title: String
        switch ev.decision {
        case .blockCleartext:
            kind = .cleartext
            title = "Unencrypted HTTP blocked"
        case .blockUnsafeScheme:
            kind = .blockedScheme
            title = "Blocked link scheme"
        case .blockEmbeddedCredentials:
            kind = .credentials
            title = "Embedded credentials blocked"
        default:
            kind = .invalidURL
            title = "Invalid web address"
        }
        recordError(tabId: tabId, kind: kind, title: title, detail: ev.reason, failedURL: ev.normalizedURL)
    }

    func recordError(tabId: Int, kind: TabModel.ErrorKind, title: String, detail: String, failedURL: String) {
        tabModel.updateError(id: tabId, kind: kind, title: title, detail: detail, failedURL: failedURL)
        syncPublished()
        persistTabs()
    }

    func clearError(tabId: Int) {
        tabModel.clearError(id: tabId)
        syncPublished()
    }

    func scheduleBackdropCapture(for tabId: Int) {
        guard !reducedTransparency, !UIAccessibility.isReduceTransparencyEnabled else { return }
        guard activeTabId == tabId, let session = sessions[tabId] else { return }
        snapshotTask?.cancel()
        snapshotTask = Task { [weak self, weak session] in
            try? await Task.sleep(nanoseconds: 80_000_000)
            guard !Task.isCancelled, let self, let session else { return }
            session.captureBackdropSnapshot(scale: PortalLayoutSpec.backdropScale) { [weak self] image in
                Task { @MainActor in
                    if let image {
                        self?.backdropImage = image
                    }
                }
            }
        }
    }

    func persistTabs() {
        prefs.savedTabsPayload = tabModel.serialize()
    }

    private func ensureSession(for tab: TabModel.Tab) -> PortalWebViewSession {
        if let existing = sessions[tab.id] {
            return existing
        }
        let session = PortalWebViewSession(tabId: tab.id, initialURL: tab.url, controller: self)
        sessions[tab.id] = session
        return session
    }

    private func syncPublished() {
        tabs = tabModel.tabs
        activeTabId = tabModel.activeTabId
    }
}
