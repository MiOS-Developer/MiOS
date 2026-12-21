import Foundation

/// Appearance mode preference matching Android PortalPreferences.ThemeMode.
public enum MiOSThemeMode: String, CaseIterable, Sendable {
    case system = "SYSTEM"
    case light = "LIGHT"
    case dark = "DARK"

    public var displayName: String {
        switch self {
        case .system: return "System"
        case .light: return "Day"
        case .dark: return "Night"
        }
    }
}

/// Runtime view of all SSOT-generated MiOS theme, layout, and desktop-matched hyprglass tokens.
/// Mirrors Android MiOSThemeTokens.java with zero hardcoded color or geometry literals.
public struct MiOSThemeTokens: Equatable, Sendable {
    public let isDark: Bool
    public let reducedTransparency: Bool
    public let scale: Double
    public let palette: MiOSThemePaletteGenerated
    public let optics: MiOSGlassOpticsGenerated

    // Convenience layout projections from MiOSLayoutTokensGenerated
    public let cornerRadiusPt: Double = MiOSLayoutTokensGenerated.cornerRadiusPt
    public let cornerRadiusSmPt: Double = MiOSLayoutTokensGenerated.cornerRadiusSmPt
    public let portalRadiusPt: Double = MiOSLayoutTokensGenerated.portalRadiusPt
    public let cornerPower: Double = MiOSLayoutTokensGenerated.cornerPowe
    public let insetPt: Double = MiOSLayoutTokensGenerated.insetPt
    public let edgeMarginPt: Double = MiOSLayoutTokensGenerated.edgeMarginPt
    public let focusWidthPt: Double = MiOSLayoutTokensGenerated.focusWidthPt
    public let touchTargetPt: Double = MiOSLayoutTokensGenerated.touchTargetPt
    public let fieldHeightPt: Double = MiOSLayoutTokensGenerated.fieldHeightPt
    public let controlHeightPt: Double = MiOSLayoutTokensGenerated.controlHeightPt
    public let rowHeightPt: Double = MiOSLayoutTokensGenerated.rowHeightPt
    public let compactHeightPt: Double = MiOSLayoutTokensGenerated.compactHeightPt
    public let heroSizePt: Double = MiOSLayoutTokensGenerated.heroSizePt
    public let shadowYPt: Double = MiOSLayoutTokensGenerated.shadowYPt
    public let shadowBlurPt: Double = MiOSLayoutTokensGenerated.shadowBlurPt
    public let gapPt: Double = MiOSLayoutTokensGenerated.gapPt
    public let dockHeightPt: Double = MiOSLayoutTokensGenerated.dockHeightPt
    public let topHeightPt: Double = MiOSLayoutTokensGenerated.topHeightPt
    public let topWidthPt: Double = MiOSLayoutTokensGenerated.topWidthPt
    public let appIconSizePt: Double = MiOSLayoutTokensGenerated.appIconSizePt
    public let appTileSizePt: Double = MiOSLayoutTokensGenerated.appTileSizePt
    public let drawerPaneMarginPt: Double = MiOSLayoutTokensGenerated.drawerPaneMarginPt
    public let panelPinnedGapPt: Double = MiOSLayoutTokensGenerated.panelPinnedGapPt
    public let panelMinHeightPt: Double = MiOSLayoutTokensGenerated.panelMinHeightPt
    public let agentGlowBloomPt: Double = MiOSLayoutTokensGenerated.agentGlowBloomPt
    public let agentGlowEnabled: Bool = MiOSLayoutTokensGenerated.agentGlowEnabled
    public let agentGlowPausedAlphaPct: Int = MiOSLayoutTokensGenerated.agentGlowPausedAlphaPct
    public let motionMs: Int = MiOSLayoutTokensGenerated.motionMs
    public let panelTransitionMs: Int = MiOSLayoutTokensGenerated.panelTransitionMs
    public let backdropFadePct: Int = MiOSLayoutTokensGenerated.backdropFadePct
    public let drawerFillPct: Int = MiOSLayoutTokensGenerated.drawerFillPct
    public let shellScrimPct: Int = MiOSLayoutTokensGenerated.shellScrimPct
    public let fsXsPt: Double = MiOSLayoutTokensGenerated.fsXsPt
    public let fsSmPt: Double = MiOSLayoutTokensGenerated.fsSmPt
    public let fsMdPt: Double = MiOSLayoutTokensGenerated.fsMdPt
    public let fsBasePt: Double = MiOSLayoutTokensGenerated.fsBasePt
    public let fsLgPt: Double = MiOSLayoutTokensGenerated.fsLgPt
    public let fsBrandPt: Double = MiOSLayoutTokensGenerated.fsBrandPt
    public let fsH1Pt: Double = MiOSLayoutTokensGenerated.fsH1Pt

    public static func resolve(
        mode: MiOSThemeMode,
        systemIsDark: Bool,
        reducedTransparency: Bool,
        scale: Double = 3.0
    ) -> MiOSThemeTokens {
        let dark: Bool
        switch mode {
        case .system: dark = systemIsDark
        case .light: dark = false
        case .dark: dark = true
        }
        return MiOSThemeTokens(
            isDark: dark,
            reducedTransparency: reducedTransparency,
            scale: max(1.0, scale),
            palette: dark ? .dark : .light,
            optics: dark ? .dark : .light
        )
    }

    public func toGlassConfig() -> MiOSGlassConfig {
        let s = max(1.0, scale)
        return MiOSGlassConfig(
            isDark: isDark,
            density: Float(s),
            cornerPower: Float(cornerPower),
            edgeThickness: Float(optics.edgeThickness),
            refractionStrength: Float(optics.refractionStrength),
            refractionFlow: Float(optics.refractionFlow),
            refractionSpread: Float(optics.refractionSpread),
            lensDistortion: Float(optics.lensDistortion),
            chromaticAberration: Float(optics.chromaticAberration),
            bevelSizePx: Float(optics.bevelSizePt * s),
            bevelAngleDeg: Float(optics.bevelAngleDeg),
            bevelStrength: Float(optics.bevelStrength),
            bevelShadow: Float(optics.bevelShadow),
            fresnelStrength: Float(optics.fresnelStrength),
            specularAngleDeg: Float(optics.specularAngleDeg),
            specularStrength: Float(optics.specularStrength),
            edgePass: Float(optics.edgePass),
            edgePassWidthPx: Float(optics.edgePassWidthPt * s),
            frostSigmaPx: Float(optics.frostSigmaPt),
            blurNoise: Float(optics.blurNoise),
            blurVibrancy: Float(optics.blurVibrancy),
            blurVibrancyDarkness: Float(optics.blurVibrancyDarkness),
            blurContrast: Float(optics.blurContrast),
            blurBrightness: Float(optics.blurBrightness),
            saturation: Float(optics.saturation),
            brightness: Float(optics.brightness),
            contrast: Float(optics.contrast),
            adaptiveDim: Float(optics.adaptiveDim),
            glassOpacity: Float(optics.glassOpacity),
            tintAlpha: Float(optics.tintAlpha),
            glassTint: palette.glassTint,
            glassFresnel: palette.glassFresnel,
            glassBevelLight: palette.glassBevelLight
        )
    }
}
