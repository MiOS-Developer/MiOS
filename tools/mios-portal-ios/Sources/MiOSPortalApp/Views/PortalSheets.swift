import MiOSPortalCore
import SwiftUI

/// Four floating MiOS glass sheets animated with SSOT `panelTransitionMs` (220ms):
/// Omnibox, Tabs, Tools (Portal Home, AI Mode, Bookmarks, History), and Settings.
struct PortalSheetHost: View {
    @ObservedObject var controller: PortalBrowserControlle

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        ZStack(alignment: .bottom) {
            if controller.activeSheet != .none {
                tokens.palette.glassScrim.swiftUIColo
                    .ignoresSafeArea()
                    .onTapGesture {
                        controller.closeSheets()
                    }

                Group {
                    switch controller.activeSheet {
                    case .omnibox:
                        OmniboxSheet(controller: controller)
                    case .tabs:
                        TabsSheet(controller: controller)
                    case .tools:
                        ToolsSheet(controller: controller)
                    case .settings:
                        SettingsSheet(controller: controller)
                    case .none:
                        EmptyView()
                    }
                }
                .padding(.horizontal, tokens.edgeMarginPt)
                .padding(.bottom, tokens.dockHeightPt + tokens.edgeMarginPt * 2)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.easeInOut(duration: PortalLayoutSpec.panelTransitionSeconds), value: controller.activeSheet)
    }
}

private struct OmniboxSheet: View {
    @ObservedObject var controller: PortalBrowserControlle
    @State private var draftURL: String = ""

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        MiOSGlassSurface(tokens: tokens, cornerRadiusPt: tokens.cornerRadiusPt, backdropImage: controller.backdropImage) {
            VStack(alignment: .leading, spacing: tokens.insetPt * 2) {
                HStack {
                    Text("Navigate")
                        .font(.system(size: tokens.fsLgPt, weight: .bold))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                    Spacer()
                    if let active = controller.activeTab {
                        OriginBadgeView(tokens: tokens, tab: active)
                    }
                }

                TextField("Enter HTTPS URL", text: $draftURL)
                    .font(.system(size: tokens.fsBasePt))
                    .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled(true)
                    .keyboardType(.URL)
                    .submitLabel(.go)
                    .onSubmit(submit)
                    .frame(minHeight: tokens.fieldHeightPt)
                    .padding(.horizontal, tokens.insetPt * 2)
                    .background(
                        RoundedRectangle(cornerRadius: tokens.cornerRadiusSmPt, style: .continuous)
                            .fill(tokens.palette.glassHover.swiftUIColor)
                            .overlay(
                                RoundedRectangle(cornerRadius: tokens.cornerRadiusSmPt, style: .continuous)
                                    .strokeBorder(tokens.palette.glassOutline.swiftUIColor, lineWidth: 1)
                            )
                    )

                HStack(spacing: tokens.insetPt * 1.5) {
                    sheetPillButton(tokens: tokens, label: "Portal Home", primary: false) {
                        controller.openPortalHome()
                    }
                    Spacer()
                    sheetPillButton(tokens: tokens, label: "Cancel", primary: false) {
                        controller.closeSheets()
                    }
                    sheetPillButton(tokens: tokens, label: "Go", primary: true, action: submit)
                }
            }
            .padding(tokens.gapPt)
        }
        .onAppear {
            draftURL = controller.activeTab?.url ?? controller.prefs.portalHomeURL
        }
    }

    private func submit() {
        controller.navigateActive(to: draftURL, userTyped: true)
        controller.closeSheets()
    }
}

private struct TabsSheet: View {
    @ObservedObject var controller: PortalBrowserControlle

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        MiOSGlassSurface(tokens: tokens, cornerRadiusPt: tokens.cornerRadiusPt, backdropImage: controller.backdropImage) {
            VStack(alignment: .leading, spacing: tokens.insetPt * 2) {
                HStack {
                    Text("Tabs (\(controller.tabs.count))")
                        .font(.system(size: tokens.fsLgPt, weight: .bold))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                    Spacer()
                    sheetPillButton(tokens: tokens, label: "New tab", primary: true) {
                        controller.newTab()
                    }
                }

                ScrollView {
                    VStack(spacing: tokens.insetPt) {
                        ForEach(controller.tabs) { tab in
                            HStack(spacing: tokens.insetPt * 1.5) {
                                Button {
                                    controller.selectTab(id: tab.id)
                                } label: {
                                    VStack(alignment: .leading, spacing: 2) {
                                        HStack(spacing: tokens.insetPt) {
                                            Text(tab.displayLabel)
                                                .font(.system(size: tokens.fsMdPt, weight: .semibold))
                                                .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                                                .lineLimit(1)
                                            OriginBadgeView(tokens: tokens, tab: tab)
                                        }
                                        Text(tab.committedOrigin.isEmpty ? tab.url : tab.committedOrigin)
                                            .font(.system(size: tokens.fsXsPt))
                                            .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
                                            .lineLimit(1)
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                }
                                .buttonStyle(.plain)

                                Button {
                                    controller.closeTab(id: tab.id)
                                } label: {
                                    Image(systemName: "xmark")
                                        .font(.system(size: tokens.fsSmPt, weight: .semibold))
                                        .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
                                        .frame(width: tokens.compactHeightPt, height: tokens.compactHeightPt)
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel("Close tab")
                            }
                            .padding(.horizontal, tokens.insetPt * 2)
                            .frame(minHeight: tokens.touchTargetPt)
                            .background(
                                RoundedRectangle(cornerRadius: tokens.cornerRadiusSmPt, style: .continuous)
                                    .fill(tab.id == controller.activeTabId
                                        ? tokens.palette.glassActive.swiftUIColo
                                        : tokens.palette.glassHover.swiftUIColor)
                            )
                        }
                    }
                }
                .frame(maxHeight: tokens.panelMinHeightPt * 1.4)
            }
            .padding(tokens.gapPt)
        }
    }
}

private struct ToolsSheet: View {
    @ObservedObject var controller: PortalBrowserControlle

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        MiOSGlassSurface(tokens: tokens, cornerRadiusPt: tokens.cornerRadiusPt, backdropImage: controller.backdropImage) {
            VStack(alignment: .leading, spacing: tokens.insetPt * 2) {
                HStack {
                    Text("MiOS AI Mode")
                        .font(.system(size: tokens.fsLgPt, weight: .bold))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                    Spacer()
                    sheetPillButton(tokens: tokens, label: "Done", primary: false) {
                        controller.closeSheets()
                    }
                }

                HStack(spacing: tokens.insetPt * 1.5) {
                    sheetPillButton(tokens: tokens, label: "Portal Home", primary: false) {
                        controller.openPortalHome()
                    }
                    sheetPillButton(tokens: tokens, label: "AI Chat", primary: true) {
                        controller.openAIChat()
                    }
                    let current = controller.activeTab?.url ?? ""
                    let saved = controller.prefs.isBookmarked(current)
                    sheetPillButton(tokens: tokens, label: saved ? "Saved" : "Bookmark", primary: false) {
                        controller.toggleBookmarkCurrent()
                    }
                }

                ScrollView {
                    VStack(alignment: .leading, spacing: tokens.insetPt) {
                        sectionHeader("Bookmarks", showClear: !controller.prefs.bookmarks.isEmpty) {
                            controller.prefs.clearBookmarks()
                            controller.objectWillChange.send()
                        }
                        if controller.prefs.bookmarks.isEmpty {
                            emptyRow("No saved bookmarks yet.")
                        } else {
                            ForEach(controller.prefs.bookmarks, id: \.self) { item in
                                linkRow(url: item)
                            }
                        }

                        sectionHeader("History", showClear: !controller.prefs.history.isEmpty) {
                            controller.prefs.clearHistory()
                            controller.objectWillChange.send()
                        }
                        .padding(.top, tokens.insetPt)
                        if controller.prefs.history.isEmpty {
                            emptyRow("No navigation history in this tab.")
                        } else {
                            ForEach(controller.prefs.history, id: \.self) { item in
                                linkRow(url: item)
                            }
                        }
                    }
                }
                .frame(maxHeight: tokens.panelMinHeightPt * 1.25)
            }
            .padding(tokens.gapPt)
        }
    }

    private func sectionHeader(_ title: String, showClear: Bool, onClear: @escaping () -> Void) -> some View {
        HStack {
            Text(title)
                .font(.system(size: tokens.fsSmPt, weight: .bold))
                .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
            Spacer()
            if showClear {
                Button("Clear", action: onClear)
                    .font(.system(size: tokens.fsXsPt, weight: .semibold))
                    .foregroundStyle(tokens.palette.link.swiftUIColor)
            }
        }
    }

    private func emptyRow(_ text: String) -> some View {
        Text(text)
            .font(.system(size: tokens.fsSmPt))
            .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
            .padding(.vertical, tokens.insetPt)
    }

    private func linkRow(url: String) -> some View {
        Button {
            controller.navigateActive(to: url, userTyped: false)
            controller.closeSheets()
        } label: {
            Text(url)
                .font(.system(size: tokens.fsSmPt))
                .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, minHeight: tokens.rowHeightPt, alignment: .leading)
                .padding(.horizontal, tokens.insetPt * 1.5)
                .background(
                    RoundedRectangle(cornerRadius: tokens.cornerRadiusSmPt, style: .continuous)
                        .fill(tokens.palette.glassHover.swiftUIColor)
                )
        }
        .buttonStyle(.plain)
    }
}

private struct SettingsSheet: View {
    @ObservedObject var controller: PortalBrowserControlle
    @State private var portalDraft: String = ""
    @State private var validationMessage: String?

    private var tokens: MiOSThemeTokens { controller.tokens }

    var body: some View {
        MiOSGlassSurface(tokens: tokens, cornerRadiusPt: tokens.cornerRadiusPt, backdropImage: controller.backdropImage) {
            VStack(alignment: .leading, spacing: tokens.insetPt * 2) {
                HStack {
                    Text("Portal settings")
                        .font(.system(size: tokens.fsLgPt, weight: .bold))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                    Spacer()
                    sheetPillButton(tokens: tokens, label: "Done", primary: false) {
                        controller.closeSheets()
                    }
                }

                VStack(alignment: .leading, spacing: tokens.insetPt) {
                    Text("Appearance")
                        .font(.system(size: tokens.fsSmPt, weight: .semibold))
                        .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
                    HStack(spacing: tokens.insetPt) {
                        ForEach(MiOSThemeMode.allCases, id: \.self) { mode in
                            sheetPillButton(
                                tokens: tokens,
                                label: mode.displayName,
                                primary: controller.themeMode == mode
                            ) {
                                controller.setThemeMode(mode)
                            }
                        }
                    }
                }

                Toggle(isOn: Binding(
                    get: { controller.reducedTransparency },
                    set: { controller.setReducedTransparency($0) }
                )) {
                    Text("Solid glass fallback")
                        .font(.system(size: tokens.fsMdPt, weight: .medium))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                }
                .tint(tokens.palette.primaryBg.swiftUIColor)

                VStack(alignment: .leading, spacing: tokens.insetPt) {
                    Text("Portal HTTPS home")
                        .font(.system(size: tokens.fsSmPt, weight: .semibold))
                        .foregroundStyle(tokens.palette.textSecondary.swiftUIColor)
                    TextField("Enter HTTPS URL", text: $portalDraft)
                        .font(.system(size: tokens.fsMdPt))
                        .foregroundStyle(tokens.palette.textPrimary.swiftUIColor)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled(true)
                        .keyboardType(.URL)
                        .frame(minHeight: tokens.fieldHeightPt)
                        .padding(.horizontal, tokens.insetPt * 2)
                        .background(
                            RoundedRectangle(cornerRadius: tokens.cornerRadiusSmPt, style: .continuous)
                                .fill(tokens.palette.glassHover.swiftUIColor)
                        )

                    // Quick presets sourced from SSOT MiOSBrandGenerated.portalPresetURLs
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: tokens.insetPt) {
                            ForEach(PortalLayoutSpec.presetPortalURLs, id: \.self) { preset in
                                Button {
                                    portalDraft = preset
                                    validationMessage = nil
                                } label: {
                                    Text(preset)
                                        .font(.system(size: tokens.fsXsPt, design: .monospaced))
                                        .foregroundStyle(tokens.palette.link.swiftUIColor)
                                        .padding(.horizontal, tokens.insetPt * 1.5)
                                        .frame(minHeight: tokens.compactHeightPt)
                                        .background(
                                            Capsule().fill(tokens.palette.glassHover.swiftUIColor)
                                        )
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }

                    if let validationMessage {
                        Text(validationMessage)
                            .font(.system(size: tokens.fsXsPt))
                            .foregroundStyle(tokens.palette.error.swiftUIColor)
                    }
                }

                HStack(spacing: tokens.insetPt * 1.5) {
                    sheetPillButton(tokens: tokens, label: "Clear cookies", primary: false) {
                        controller.clearWebData()
                    }
                    Spacer()
                    sheetPillButton(tokens: tokens, label: "Save", primary: true) {
                        if controller.savePortalHomeURL(portalDraft) {
                            validationMessage = nil
                            controller.closeSheets()
                        } else {
                            validationMessage = "Enter a valid HTTPS URL with no embedded credentials."
                        }
                    }
                }

                if let status = controller.statusBanner {
                    Text(status)
                        .font(.system(size: tokens.fsXsPt))
                        .foregroundStyle(tokens.palette.ok.swiftUIColor)
                }
            }
            .padding(tokens.gapPt)
        }
        .onAppear {
            portalDraft = controller.prefs.portalHomeURL
            validationMessage = nil
        }
    }
}

struct OriginBadgeView: View {
    let tokens: MiOSThemeTokens
    let tab: TabModel.Tab

    var body: some View {
        let label = tab.lookalikeWarning ? "Different origin" : (tab.isPortal ? "Portal" : "HTTPS")
        let tint = tab.lookalikeWarning
            ? tokens.palette.warn.swiftUIColo
            : (tab.isPortal ? tokens.palette.ok.swiftUIColor : tokens.palette.info.swiftUIColor)
        Text(label)
            .font(.system(size: tokens.fsXsPt, weight: .bold))
            .foregroundStyle(tint)
            .padding(.horizontal, tokens.insetPt * 1.2)
            .padding(.vertical, 2)
            .background(Capsule().fill(tint.opacity(0.16)))
    }
}

private func sheetPillButton(
    tokens: MiOSThemeTokens,
    label: String,
    primary: Bool,
    action: @escaping () -> Void
) -> some View {
    Button(action: action) {
        Text(label)
            .font(.system(size: tokens.fsSmPt, weight: .semibold))
            .foregroundStyle(primary ? tokens.palette.primaryFg.swiftUIColor : tokens.palette.textPrimary.swiftUIColor)
            .frame(minHeight: tokens.controlHeightPt)
            .padding(.horizontal, tokens.insetPt * 2)
            .background(
                Capsule()
                    .fill(primary ? tokens.palette.primaryBg.swiftUIColor : tokens.palette.glassHover.swiftUIColor)
            )
    }
    .buttonStyle(.plain)
}
