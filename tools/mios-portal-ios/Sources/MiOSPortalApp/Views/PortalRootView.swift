import MiOSPortalCore
import SwiftUI

/// Bottom-dock-only edge-to-edge MiOS Portal browser chrome for iPhone.
/// Invariants:
/// - Zero top bar and zero stacked secondary dock rows.
/// - Single 56pt (`dockHeightPt`) floating capsule (`cornerRadiusPt` = 28pt,
///   `edgeMarginPt` = 8pt, `insetPt` = 6pt) hosting Back, Forward, Omnibox pill,
///   Tabs badge, Tools (with SSOT `agent_glow` ring), and Settings.
struct PortalRootView: View {
    @ObservedObject var controller: PortalBrowserControlle
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.displayScale) private var displayScale

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        ZStack(alignment: .bottom) {
            tokens.palette.pageBg.swiftUIColo
                .ignoresSafeArea()

            // 100% edge-to-edge webpage canvas behind status bar and floating dock
            if let session = controller.activeSession {
                PortalWebViewContainer(session: session)
                    .ignoresSafeArea(edges: [.top, .bottom])
            }

            if let active = controller.activeTab, active.errorKind != .none {
                PortalErrorOverlay(controller: controller, tab: active)
            }

            PortalSheetHost(controller: controller)

            floatingBottomDock
                .padding(.horizontal, tokens.edgeMarginPt)
                .padding(.bottom, tokens.edgeMarginPt)
                .ignoresSafeArea(.keyboard, edges: .bottom)
        }
        .onAppear {
            controller.updateEnvironment(systemIsDark: colorScheme == .dark, scale: Double(displayScale))
        }
        .onChange(of: colorScheme) { newScheme in
            controller.updateEnvironment(systemIsDark: newScheme == .dark, scale: Double(displayScale))
        }
        .onChange(of: displayScale) { newScale in
            controller.updateEnvironment(systemIsDark: colorScheme == .dark, scale: Double(newScale))
        }
    }

    private var floatingBottomDock: some View {
        MiOSGlassSurface(
            tokens: tokens,
            cornerRadiusPt: MiOSGlassGeometry.dockCapsuleRadius(heightPt: tokens.dockHeightPt),
            backdropImage: controller.backdropImage
        ) {
            HStack(spacing: tokens.insetPt) {
                dockIconButton(
                    systemName: "chevron.left",
                    label: "Back",
                    enabled: controller.activeTab?.canGoBack ?? false
                ) {
                    controller.goBack()
                }

                dockIconButton(
                    systemName: "chevron.right",
                    label: "Forward",
                    enabled: controller.activeTab?.canGoForward ?? false
                ) {
                    controller.goForward()
                }

                omniboxTriggerPill

                tabsBadgeButton

                toolsGlowButton

                dockIconButton(
                    systemName: "slider.horizontal.3",
                    label: "Settings",
                    enabled: true
                ) {
                    controller.openSheet(.settings)
                }
            }
            .padding(.horizontal, tokens.insetPt)
            .frame(height: tokens.dockHeightPt)
        }
    }

    private var omniboxTriggerPill: some View {
        Button {
            controller.openSheet(.omnibox)
        } label: {
            HStack(spacing: tokens.insetPt) {
                Image(systemName: (controller.activeTab?.lookalikeWarning ?? false) ? "exclamationmark.triangle.fill" : "lock.fill")
                    .font(.system(size: tokens.fsXsPt, weight: .semibold))
                    .foregroundStyle(
                        (controller.activeTab?.lookalikeWarning ?? false)
                            ? tokens.palette.warn.swiftUIColo
                            : ((controller.activeTab?.isPortal ?? false)
                                ? tokens.palette.ok.swiftUIColo
                                : tokens.palette.textSecondary.swiftUIColor)
                    )

                Text(omniboxLabel)
                    .font(.system(size: tokens.fsSmPt, weight: .medium))
                    .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            .frame(maxWidth: .infinity, minHeight: tokens.controlHeightPt)
            .padding(.horizontal, tokens.insetPt * 1.5)
            .background(
                Capsule()
                    .fill(tokens.palette.glassHover.swiftUIColor)
            )
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Navigate")
    }

    private var omniboxLabel: String {
        guard let tab = controller.activeTab else { return MiOSBrandGenerated.appShortName }
        if !tab.committedOrigin.isEmpty {
            return tab.committedOrigin.replacingOccurrences(of: "https://", with: "")
        }
        return MiOSBrandGenerated.appShortName
    }

    private var tabsBadgeButton: some View {
        Button {
            controller.openSheet(.tabs)
        } label: {
            Text("\(controller.tabs.count)")
                .font(.system(size: tokens.fsXsPt, weight: .bold))
                .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                .frame(width: tokens.controlHeightPt * 0.72, height: tokens.controlHeightPt * 0.72)
                .overlay(
                    RoundedRectangle(cornerRadius: tokens.insetPt, style: .continuous)
                        .strokeBorder(tokens.palette.textPrimary.swiftUIColor, lineWidth: max(1.2, tokens.focusWidthPt * 0.75))
                )
                .frame(width: tokens.touchTargetPt, height: tokens.touchTargetPt)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Tabs")
    }

    private var toolsGlowButton: some View {
        Button {
            controller.openSheet(.tools)
        } label: {
            ZStack {
                MiOSAgentGlowRing(tokens: tokens, active: controller.activeSheet == .tools)
                    .frame(width: tokens.controlHeightPt, height: tokens.controlHeightPt)
                Image(systemName: "sparkles")
                    .font(.system(size: tokens.fsMdPt, weight: .semibold))
                    .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
            }
            .frame(width: tokens.touchTargetPt, height: tokens.touchTargetPt)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Tools")
    }

    private func dockIconButton(
        systemName: String,
        label: String,
        enabled: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: systemName)
                .font(.system(size: tokens.fsMdPt, weight: .semibold))
                .foregroundStyle(tokens.palette.textPrimary.swiftUIColor.opacity(enabled ? 1.0 : 0.35))
                .frame(width: tokens.touchTargetPt * 0.86, height: tokens.touchTargetPt)
        }
        .disabled(!enabled)
        .buttonStyle(.plain)
        .accessibilityLabel(label)
    }
}
