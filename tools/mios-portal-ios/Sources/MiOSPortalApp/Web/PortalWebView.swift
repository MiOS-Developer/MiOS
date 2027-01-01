import Combine
import Foundation
import MiOSPortalCore
import SwiftUI
import UIKit
import WebKit

/// Hardened native WKWebView host without JS message bridges, script evaluation, or TLS bypasses.
/// Every navigation action and response is validated strictly through `PortalUriPolicy`.
@MainActor
final class PortalWebViewSession: NSObject, WKNavigationDelegate, WKUIDelegate {
    let tabId: Int
    let webView: WKWebView
    private weak var controller: PortalBrowserController?
    private var observations: [NSKeyValueObservation] = []

    init(tabId: Int, initialURL: String, controller: PortalBrowserController) {
        self.tabId = tabId
        self.controller = controller

        let config = WKWebViewConfiguration()
        config.websiteDataStore = .default()
        config.allowsInlineMediaPlayback = true
        config.allowsPictureInPictureMediaPlayback = true
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        // Explicitly register NO script message handlers and NO user scripts.
        config.userContentController = WKUserContentController()

        let wv = WKWebView(frame: .zero, configuration: config)
        wv.isOpaque = false
        wv.allowsBackForwardNavigationGestures = true
        wv.allowsLinkPreview = false
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        self.webView = wv

        super.init()
        wv.navigationDelegate = self
        wv.uiDelegate = self
        attachObservers()
        applyTheme(controller.tokens)

        let ev = PortalUriPolicy.evaluate(initialURL, portalOrigin: controller.prefs.portalOrigin)
        if ev.isAllowed, let url = URL(string: ev.normalizedURL) {
            wv.load(URLRequest(url: url))
        } else {
            controller.recordPolicyBlock(tabId: tabId, evaluation: ev)
        }
    }

    func applyTheme(_ tokens: MiOSThemeTokens) {
        webView.backgroundColor = tokens.palette.pageBg.uiColor
        webView.scrollView.backgroundColor = tokens.palette.pageBg.uiColor
    }

    func loadValidated(rawURL: String, userTyped: Bool) {
        guard let controller else { return }
        let portalOrigin = controller.prefs.portalOrigin
        let ev = userTyped
            ? PortalUriPolicy.evaluateUserInput(rawURL, portalOrigin: portalOrigin)
            : PortalUriPolicy.evaluate(rawURL, portalOrigin: portalOrigin)
        guard ev.isAllowed, let url = URL(string: ev.normalizedURL) else {
            controller.recordPolicyBlock(tabId: tabId, evaluation: ev)
            return
        }
        controller.clearError(tabId: tabId)
        controller.updateCommitted(tabId: tabId, evaluation: ev)
        webView.load(URLRequest(url: url))
    }

    func captureBackdropSnapshot(scale: Double, completion: @escaping (UIImage?) -> Void) {
        let bounds = webView.bounds
        guard bounds.width > 16, bounds.height > 16 else {
            completion(nil)
            return
        }
        let config = WKSnapshotConfiguration()
        config.rect = bounds
        config.snapshotWidth = NSNumber(value: max(8.0, Double(bounds.width) * scale))
        config.afterScreenUpdates = false
        webView.takeSnapshot(with: config) { image, _ in
            completion(image)
        }
    }

    private func attachObservers() {
        observations = [
            webView.observe(\.title, options: [.new]) { [weak self] wv, _ in
                Task { @MainActor in
                    guard let self, let controller = self.controller else { return }
                    controller.updateNavigation(tabId: self.tabId, title: wv.title)
                }
            },
            webView.observe(\.estimatedProgress, options: [.new]) { [weak self] wv, _ in
                Task { @MainActor in
                    guard let self, let controller = self.controller else { return }
                    controller.updateNavigation(tabId: self.tabId, progress: Int((wv.estimatedProgress * 100.0).rounded()))
                }
            },
            webView.observe(\.isLoading, options: [.new]) { [weak self] wv, _ in
                Task { @MainActor in
                    guard let self, let controller = self.controller else { return }
                    controller.updateNavigation(
                        tabId: self.tabId,
                        isLoading: wv.isLoading,
                        canGoBack: wv.canGoBack,
                        canGoForward: wv.canGoForward
                    )
                }
            },
            webView.observe(\.canGoBack, options: [.new]) { [weak self] wv, _ in
                Task { @MainActor in
                    guard let self, let controller = self.controller else { return }
                    controller.updateNavigation(tabId: self.tabId, canGoBack: wv.canGoBack)
                }
            },
            webView.observe(\.canGoForward, options: [.new]) { [weak self] wv, _ in
                Task { @MainActor in
                    guard let self, let controller = self.controller else { return }
                    controller.updateNavigation(tabId: self.tabId, canGoForward: wv.canGoForward)
                }
            },
        ]
    }

    // MARK: - WKNavigationDelegate

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let controller else {
            decisionHandler(.cancel)
            return
        }
        guard let urlString = navigationAction.request.url?.absoluteString else {
            decisionHandler(.cancel)
            return
        }
        let ev = PortalUriPolicy.evaluate(urlString, portalOrigin: controller.prefs.portalOrigin)
        if !ev.isAllowed {
            if navigationAction.targetFrame?.isMainFrame ?? true {
                controller.recordPolicyBlock(tabId: tabId, evaluation: ev)
            }
            decisionHandler(.cancel)
            return
        }
        if navigationAction.targetFrame?.isMainFrame ?? false {
            controller.clearError(tabId: tabId)
            controller.updateCommitted(tabId: tabId, evaluation: ev)
        }
        decisionHandler(.allow)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        guard let controller,
              let urlString = navigationResponse.response.url?.absoluteString else {
            decisionHandler(.cancel)
            return
        }
        let ev = PortalUriPolicy.evaluate(urlString, portalOrigin: controller.prefs.portalOrigin)
        if !ev.isAllowed {
            if navigationResponse.isForMainFrame {
                controller.recordPolicyBlock(tabId: tabId, evaluation: ev)
            }
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        guard let controller, let urlString = webView.url?.absoluteString else { return }
        let ev = PortalUriPolicy.evaluate(urlString, portalOrigin: controller.prefs.portalOrigin)
        if ev.isAllowed {
            controller.clearError(tabId: tabId)
            controller.updateCommitted(tabId: tabId, evaluation: ev)
            controller.prefs.recordHistory(ev.normalizedURL)
        }
        controller.scheduleBackdropCapture(for: tabId)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let controller else { return }
        controller.updateNavigation(
            tabId: tabId,
            title: webView.title,
            isLoading: false,
            progress: 100,
            canGoBack: webView.canGoBack,
            canGoForward: webView.canGoForward
        )
        controller.scheduleBackdropCapture(for: tabId)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        handleLoadError(error)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        handleLoadError(error)
    }

    func webView(
        _ webView: WKWebView,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        // Strict TLS: never bypass certificate validation for server trust challenges.
        if challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust {
            completionHandler(.cancelAuthenticationChallenge, nil)
            return
        }
        completionHandler(.performDefaultHandling, nil)
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        guard let controller else { return }
        controller.recordError(
            tabId: tabId,
            kind: .rendererGone,
            title: "Page process stopped",
            detail: "The web content process ended unexpectedly. Tap Retry to reload.",
            failedURL: webView.url?.absoluteString ?? ""
        )
    }

    // MARK: - WKUIDelegate

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        // Keep popups inside a validated tab rather than spawning unmanaged windows.
        if let urlString = navigationAction.request.url?.absoluteString {
            loadValidated(rawURL: urlString, userTyped: false)
        }
        return nil
    }

    private func handleLoadError(_ error: Error) {
        guard let controller else { return }
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled {
            return
        }
        let isTLS = nsError.domain == NSURLErrorDomain && [
            NSURLErrorServerCertificateHasBadDate,
            NSURLErrorServerCertificateUntrusted,
            NSURLErrorServerCertificateHasUnknownRoot,
            NSURLErrorServerCertificateNotYetValid,
            NSURLErrorClientCertificateRejected,
            NSURLErrorSecureConnectionFailed,
        ].contains(nsError.code)
        let failed = (nsError.userInfo[NSURLErrorFailingURLStringErrorKey] as? String)
            ?? webView.url?.absoluteString
            ?? ""
        if isTLS {
            controller.recordError(
                tabId: tabId,
                kind: .tls,
                title: "Certificate verification failed",
                detail: "The site certificate could not be verified. Connection cancelled for safety.",
                failedURL: failed
            )
        } else {
            controller.recordError(
                tabId: tabId,
                kind: .offline,
                title: "Unable to reach site",
                detail: nsError.localizedDescription,
                failedURL: failed
            )
        }
    }

    deinit {
        observations.removeAll()
    }
}

/// Hosts the active tab's `WKWebView` cleanly inside SwiftUI without recreating it on redraws.
struct PortalWebViewContainer: UIViewRepresentable {
    let session: PortalWebViewSession

    func makeUIView(context: Context) -> UIView {
        let host = UIView(frame: .zero)
        host.clipsToBounds = true
        attach(session.webView, into: host)
        return host
    }

    func updateUIView(_ host: UIView, context: Context) {
        if host.subviews.first !== session.webView {
            host.subviews.forEach { $0.removeFromSuperview() }
            attach(session.webView, into: host)
        }
    }

    private func attach(_ webView: WKWebView, into host: UIView) {
        webView.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(webView)
        NSLayoutConstraint.activate([
            webView.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            webView.trailingAnchor.constraint(equalTo: host.trailingAnchor),
            webView.topAnchor.constraint(equalTo: host.topAnchor),
            webView.bottomAnchor.constraint(equalTo: host.bottomAnchor),
        ])
    }
}
