import XCTest
@testable import MiOSPortalCore

final class MiOSPortalCoreTests: XCTestCase {
    func testFrostSigmaMatchesDesktopFormula() {
        XCTAssertEqual(MiOSGlassGeometry.frostSigma(strength: 0.25, iterations: 2.0), 1.4142, accuracy: 0.0001)
        XCTAssertEqual(MiOSGlassGeometry.frostSigma(strength: 0.0, iterations: 3.0), 0.0, accuracy: 0.0001)
        XCTAssertEqual(MiOSGlassGeometry.frostSigma(strength: 1.0, iterations: 0.2), 4.0, accuracy: 0.0001)
        XCTAssertEqual(MiOSGlassGeometry.frostSigma(strength: 1.0, iterations: 99.0), 4.0 * sqrt(5.0), accuracy: 0.0001)
    }

    func testLayoutSpecSingleBottomDockAndZeroTopBar() {
        XCTAssertFalse(PortalLayoutSpec.hasTopBar)
        XCTAssertTrue(PortalLayoutSpec.singleBottomDock)
        XCTAssertEqual(PortalLayoutSpec.dockHeightPt, 56.0)
        XCTAssertEqual(PortalLayoutSpec.dockEdgeMarginPt, 8.0)
        XCTAssertEqual(PortalLayoutSpec.dockInsetPt, 6.0)
        XCTAssertEqual(PortalLayoutSpec.dockCornerRadiusPt, 28.0)
        XCTAssertEqual(MiOSGlassGeometry.dockCapsuleRadius(heightPt: PortalLayoutSpec.dockHeightPt), 28.0)
        XCTAssertEqual(PortalLayoutSpec.innerCornerRadiusPt, 22.0)
        XCTAssertEqual(PortalLayoutSpec.panelTransitionMs, 220)
        XCTAssertTrue(PortalLayoutSpec.presetPortalURLs.contains("https://portal.taildd86d0.ts.net/"))
    }

    func testUniformsMatchAndroidGlassContract() {
        let light = MiOSThemeTokens.resolve(mode: .light, systemIsDark: true, reducedTransparency: false, scale: 3.0)
        let dark = MiOSThemeTokens.resolve(mode: .dark, systemIsDark: false, reducedTransparency: false, scale: 3.0)

        let ul = MiOSGlassUniformsSnapshot.compute(
            width: 390, height: 56, offsetX: 0, offsetY: 0, scaleX: 0.25, scaleY: 0.25,
            radiusPx: 84, config: light.toGlassConfig(),
            fillColor: light.palette.glassFill, fillAlpha: Float(light.optics.fillPct) / 100.0,
            outlineColor: light.palette.glassOutline, outlineAlpha: Float(light.optics.outlinePct) / 100.0
        )
        let ud = MiOSGlassUniformsSnapshot.compute(
            width: 390, height: 56, offsetX: 0, offsetY: 0, scaleX: 0.25, scaleY: 0.25,
            radiusPx: 84, config: dark.toGlassConfig(),
            fillColor: dark.palette.glassFill, fillAlpha: Float(dark.optics.fillPct) / 100.0,
            outlineColor: dark.palette.glassOutline, outlineAlpha: Float(dark.optics.outlinePct) / 100.0
        )

        XCTAssertEqual(ul.frostRadius, Float(light.optics.frostSigmaPt) * 3.0, accuracy: 0.001)
        XCTAssertEqual(ul.edgePassWidth, Float(light.optics.edgePassWidthPt) * 3.0, accuracy: 0.001)
        XCTAssertEqual(ul.brightness, Float(light.optics.brightness), accuracy: 0.001)
        XCTAssertEqual(ud.brightness, Float(dark.optics.brightness * dark.optics.blurBrightness), accuracy: 0.001)
        XCTAssertEqual(ul.adaptiveDim, 0.0, accuracy: 0.001)
        XCTAssertEqual(ud.adaptiveDim, 0.1, accuracy: 0.001)
        XCTAssertEqual(ul.tintAlpha, 0.0, accuracy: 0.001)
        XCTAssertEqual(ud.tintAlpha, 0.08, accuracy: 0.001)
        XCTAssertEqual(ul.refractionFlow, 0.6, accuracy: 0.001)
        XCTAssertEqual(ul.edgeGain, 1.0, accuracy: 0.001)
    }

    func testSuperellipseAndBevelMath() {
        XCTAssertEqual(MiOSGlassGeometry.superellipseHandle(power: 2.0), 0.0, accuracy: 0.0001)
        XCTAssertGreaterThan(MiOSGlassGeometry.superellipseHandle(power: 4.0), 0.0)
        let off = MiOSGlassGeometry.bevelOffset(angleDeg: 0.0, bevelSizePt: 10.0)
        XCTAssertEqual(off.dx, 0.0, accuracy: 0.0001)
        XCTAssertEqual(off.dy, 2.5, accuracy: 0.0001)
    }

    func testPortalUriPolicyStrictHTTPSAndOrigin() {
        let portal = PortalUriPolicy.parsePortalOrigin("https://portal.taildd86d0.ts.net/")
        XCTAssertNotNil(portal)

        let okPortal = PortalUriPolicy.evaluate("https://PORTAL.TAILDD86D0.TS.NET/chat", portalOrigin: portal)
        XCTAssertEqual(okPortal.decision, .allowPortal)
        XCTAssertTrue(okPortal.isPortal)
        XCTAssertFalse(okPortal.lookalikeWarning)

        let okExt = PortalUriPolicy.evaluate("https://example.org/docs", portalOrigin: portal)
        XCTAssertEqual(okExt.decision, .allowExternalHTTPS)
        XCTAssertFalse(okExt.isPortal)
        XCTAssertFalse(okExt.lookalikeWarning)

        let lookalikeSuffix = PortalUriPolicy.evaluate("https://portal.taildd86d0.ts.net.evil.example/", portalOrigin: portal)
        XCTAssertEqual(lookalikeSuffix.decision, .allowExternalHTTPS)
        XCTAssertTrue(lookalikeSuffix.lookalikeWarning)

        let lookalikePort = PortalUriPolicy.evaluate("https://portal.taildd86d0.ts.net:8443/", portalOrigin: portal)
        XCTAssertEqual(lookalikePort.decision, .allowExternalHTTPS)
        XCTAssertTrue(lookalikePort.lookalikeWarning)

        XCTAssertEqual(PortalUriPolicy.evaluate("http://portal.taildd86d0.ts.net/", portalOrigin: portal).decision, .blockCleartext)
        XCTAssertEqual(PortalUriPolicy.evaluateUserInput("http://example.com", portalOrigin: portal).decision, .blockCleartext)
        XCTAssertEqual(PortalUriPolicy.evaluate("javascript:alert(1)", portalOrigin: portal).decision, .blockUnsafeScheme)
        XCTAssertEqual(PortalUriPolicy.evaluate("file:///etc/passwd", portalOrigin: portal).decision, .blockUnsafeScheme)
        XCTAssertEqual(PortalUriPolicy.evaluate("data:text/html,hi", portalOrigin: portal).decision, .blockUnsafeScheme)
        XCTAssertEqual(PortalUriPolicy.evaluate("https://user:pass@portal.taildd86d0.ts.net/", portalOrigin: portal).decision, .blockEmbeddedCredentials)
        XCTAssertEqual(PortalUriPolicy.evaluateUserInput("//evil.example/", portalOrigin: portal).decision, .blockInvalid)
        XCTAssertEqual(PortalUriPolicy.evaluateUserInput("portal.taildd86d0.ts.net", portalOrigin: portal).decision, .allowPortal)
        XCTAssertEqual(PortalUriPolicy.evaluate("https://example.org\\@evil.com", portalOrigin: portal).decision, .blockInvalid)
        XCTAssertEqual(PortalUriPolicy.evaluate("https://example.org:99999/", portalOrigin: portal).decision, .blockInvalid)
    }

    func testTabModelLifecycleAndWireCompatibility() {
        let model = TabModel()
        let home = "https://mios.your-tailnet.ts.net/"
        let t1 = model.createTab(url: home, title: "Portal", select: true)!
        let t2 = model.createTab(url: "https://example.org/", title: "Pipe|Title\\Check", select: true)!
        model.updateCommitted(id: t2.id, url: "https://example.org/a", originDisplay: "https://example.org", isPortal: false, lookalikeWarning: true)
        model.updateError(id: t1.id, kind: .tls, title: "TLS Error", detail: "Untrusted", failedURL: home)

        let payload = model.serialize()
        XCTAssertTrue(payload.hasPrefix("v1|"))

        let restored = TabModel.deserialize(payload, fallbackHomeURL: home)
        XCTAssertEqual(restored.count, 2)
        XCTAssertEqual(restored.activeTabId, t2.id)
        XCTAssertEqual(restored.findById(t2.id)?.title, "Pipe|Title\\Check")
        XCTAssertEqual(restored.findById(t1.id)?.errorKind, .tls)

        restored.closeTab(id: t2.id, fallbackHomeURL: home)
        XCTAssertEqual(restored.activeTabId, t1.id)
        restored.closeTab(id: t1.id, fallbackHomeURL: home)
        XCTAssertEqual(restored.count, 1)
    }

    func testPortalPreferencesValidation() {
        final class MemoryStore: PortalKeyValueStore {
            var strings: [String: String] = [:]
            var bools: [String: Bool] = [:]
            func string(forKey key: String) -> String? { strings[key] }
            func bool(forKey key: String) -> Bool { bools[key] ?? false }
            func set(_ value: String?, forKey key: String) { strings[key] = value }
            func set(_ value: Bool, forKey key: String) { bools[key] = value }
            func removeObject(forKey key: String) { strings.removeValue(forKey: key); bools.removeValue(forKey: key) }
        }

        let prefs = PortalPreferences(store: MemoryStore())
        XCTAssertEqual(prefs.portalHomeURL, "https://mios.your-tailnet.ts.net/")
        XCTAssertFalse(prefs.setPortalHomeURL("http://insecure.example/"))
        XCTAssertFalse(prefs.setPortalHomeURL("javascript:void(0)"))
        XCTAssertTrue(prefs.setPortalHomeURL("https://portal.taildd86d0.ts.net/"))
        XCTAssertEqual(prefs.portalOrigin?.host, "portal.taildd86d0.ts.net")

        XCTAssertTrue(prefs.toggleBookmark("https://portal.taildd86d0.ts.net/"))
        XCTAssertTrue(prefs.isBookmarked("https://portal.taildd86d0.ts.net/"))
        XCTAssertFalse(prefs.toggleBookmark("http://evil.example/"))
        prefs.recordHistory("https://example.org/")
        XCTAssertEqual(prefs.history, ["https://example.org/"])
        prefs.recordHistory("file:///etc/passwd")
        XCTAssertEqual(prefs.history.count, 1)
        prefs.recordHistory("https://example.org/callback?code=SEC123&page=2&access%5Ftoken=tok#id_token=jwt")
        XCTAssertEqual(prefs.history.first, "https://example.org/callback?page=2")
    }

    func testResolveDefaultHomeAndSensitiveParamRedaction() {
        let fallback = "https://mios.your-tailnet.ts.net/"
        XCTAssertEqual(PortalUriPolicy.resolveDefaultHome(packagedPreset: "https://PORTAL.example", fallback: fallback), "https://portal.example/")
        XCTAssertEqual(PortalUriPolicy.resolveDefaultHome(packagedPreset: "http://portal.example/", fallback: fallback), fallback)
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams("https://example.org/docs?q=glass&token=secret#overview"), "https://example.org/docs?q=glass#overview")
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams("https://user:pw@example.org/oauth?X-Amz-Signature=sig#access_token=a"), "https://example.org/oauth")
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams("https://example.org/#/callback?code=123&state=xyz"), "https://example.org/#/callback")
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams("https://example.org/?token=outer#/callback?code=123&page=2&access%5Ftoken=tok"), "https://example.org/#/callback?page=2")
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams("https://example.org/#?code=123"), "https://example.org/")
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams("https://example.org/#/overview"), "https://example.org/#/overview")
        XCTAssertEqual(PortalUriPolicy.redactSensitiveParams(nil), "")
    }
}
