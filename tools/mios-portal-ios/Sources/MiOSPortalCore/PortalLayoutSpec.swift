import Foundation

/// Single-source-of-truth structural layout spec derived strictly from MiOSLayoutTokensGenerated.
/// Enforces the zero-top-bar, single 56pt floating bottom dock contract across iPhone and Android.
public enum PortalLayoutSpec {
    public static let hasTopBar: Bool = false
    public static let singleBottomDock: Bool = true
    public static let dockHeightPt: Double = MiOSLayoutTokensGenerated.dockHeightPt
    public static let dockEdgeMarginPt: Double = MiOSLayoutTokensGenerated.edgeMarginPt
    public static let dockInsetPt: Double = MiOSLayoutTokensGenerated.insetPt
    public static let dockCornerRadiusPt: Double = MiOSLayoutTokensGenerated.cornerRadiusPt
    public static let innerCornerRadiusPt: Double = MiOSLayoutTokensGenerated.cornerRadiusSmPt
    public static let portalRadiusPt: Double = MiOSLayoutTokensGenerated.portalRadiusPt
    public static let panelTransitionMs: Int = MiOSLayoutTokensGenerated.panelTransitionMs
    public static let panelTransitionSeconds: Double = Double(MiOSLayoutTokensGenerated.panelTransitionMs) / 1000.0
    public static let backdropScale: Double = 0.25
    public static let presetPortalURLs: [String] = MiOSBrandGenerated.portalPresetURLs
    public static let defaultPortalURL: String = MiOSBrandGenerated.defaultPortalURL
}
