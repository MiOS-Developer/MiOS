// swift-tools-version: 5.9
// Zero third-party runtime dependencies: pure Foundation core compiles & tests on Linux and macOS.
import PackageDescription

let package = Package(
    name: "MiOSPortalCore",
    platforms: [
        .iOS(.v16),
        .macOS(.v13),
    ],
    products: [
        .library(
            name: "MiOSPortalCore",
            targets: ["MiOSPortalCore"]
        ),
    ],
    targets: [
        .target(
            name: "MiOSPortalCore",
            path: "Sources/MiOSPortalCore"
        ),
        .testTarget(
            name: "MiOSPortalCoreTests",
            dependencies: ["MiOSPortalCore"],
            path: "Tests/MiOSPortalCoreTests"
        ),
    ]
)
