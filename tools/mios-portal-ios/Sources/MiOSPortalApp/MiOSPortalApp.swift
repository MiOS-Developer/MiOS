import MiOSPortalCore
import SwiftUI

@main
struct MiOSPortalApp: App {
    @StateObject private var controller = PortalBrowserController()

    var body: some Scene {
        WindowGroup {
            PortalRootView(controller: controller)
                .preferredColorScheme(preferredScheme)
                .onOpenURL { url in
                    controller.handleIncomingURL(url)
                }
        }
    }

    private var preferredScheme: ColorScheme? {
        switch controller.themeMode {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }
}
