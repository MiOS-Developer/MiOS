import MiOSPortalCore
import SwiftUI

/// Concentric NanoKVM `agent_glow` ring rendered exclusively from SSOT tokens.
struct MiOSAgentGlowRing: View {
    let tokens: MiOSThemeTokens
    let active: Bool

    var body: some View {
        if tokens.agentGlowEnabled {
            let alphaFactor = active ? 1.0 : Double(tokens.agentGlowPausedAlphaPct) / 100.0
            let gradient = AngularGradient(
                gradient: Gradient(colors: [
                    tokens.palette.agentGlow0.swiftUIColor.opacity(alphaFactor),
                    tokens.palette.agentGlow1.swiftUIColor.opacity(alphaFactor),
                    tokens.palette.agentGlow2.swiftUIColor.opacity(alphaFactor),
                    tokens.palette.agentGlow0.swiftUIColor.opacity(alphaFactor),
                ]),
                center: .cente
            )
            Circle()
                .strokeBorder(gradient, lineWidth: tokens.focusWidthPt)
                .shadow(
                    color: tokens.palette.agentGlow0.swiftUIColor.opacity(active ? 0.5 : 0.0),
                    radius: tokens.agentGlowBloomPt
                )
        }
    }
}
