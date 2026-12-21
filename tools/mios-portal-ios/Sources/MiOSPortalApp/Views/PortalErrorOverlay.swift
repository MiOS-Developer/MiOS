import MiOSPortalCore
import SwiftUI

/// Recoverable glass error card matching Android errorOverlay (Offline, TLS, Cleartext, Unsafe scheme, Credentials, Invalid URL, Process stopped).
struct PortalErrorOverlay: View {
    @ObservedObject var controller: PortalBrowserControlle
    let tab: TabModel.Tab

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        ZStack {
            tokens.palette.glassScrim.swiftUIColo
                .ignoresSafeArea()

            MiOSGlassSurface(
                tokens: tokens,
                cornerRadiusPt: tokens.cornerRadiusPt,
                backdropImage: controller.backdropImage
            ) {
                VStack(spacing: tokens.gapPt) {
                    Image(systemName: iconName)
                        .font(.system(size: tokens.heroSizePt * 0.65, weight: .semibold))
                        .foregroundStyle(tokens.palette.warn.swiftUIColor)

                    Text(tab.errorTitle)
                        .font(.system(size: tokens.fsLgPt, weight: .bold))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                        .multilineTextAlignment(.center)

                    if !tab.errorDetail.isEmpty {
                        Text(tab.errorDetail)
                            .font(.system(size: tokens.fsMdPt))
                            .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
                            .multilineTextAlignment(.center)
                    }

                    if !tab.failedURL.isEmpty {
                        Text(tab.failedURL)
                            .font(.system(size: tokens.fsXsPt, design: .monospaced))
                            .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
                            .lineLimit(3)
                            .truncationMode(.middle)
                            .multilineTextAlignment(.center)
                    }

                    HStack(spacing: tokens.insetPt * 2) {
                        pillButton(label: "Retry", primary: true) {
                            controller.retryActiveTab()
                        }
                        pillButton(label: "Edit address", primary: false) {
                            controller.openSheet(.omnibox)
                        }
                    }

                    pillButton(label: "Portal Home", primary: false) {
                        controller.openPortalHome()
                    }
                }
                .padding(tokens.gapPt + tokens.insetPt)
            }
            .padding(.horizontal, tokens.edgeMarginPt + tokens.gapPt)
        }
    }

    private var iconName: String {
        switch tab.errorKind {
        case .tls: return "lock.slash.fill"
        case .cleartext: return "exclamationmark.shield.fill"
        case .blockedScheme, .credentials: return "hand.raised.fill"
        case .rendererGone: return "arrow.triangle.2.circlepath.circle.fill"
        default: return "wifi.slash"
        }
    }

    private func pillButton(label: String, primary: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(label)
                .font(.system(size: tokens.fsMdPt, weight: .semibold))
                .foregroundStyle(primary ? tokens.palette.primaryFg.swiftUIColor : tokens.palette.textPrimary.swiftUIColor)
                .frame(minHeight: tokens.controlHeightPt)
                .padding(.horizontal, tokens.gapPt)
                .background(
                    Capsule()
                        .fill(primary ? tokens.palette.primaryBg.swiftUIColor : tokens.palette.glassHover.swiftUIColor)
                )
        }
        .buttonStyle(.plain)
    }
}
