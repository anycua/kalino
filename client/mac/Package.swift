// swift-tools-version:5.10
// The Mac client: kalino-agent, a small resident server on the Mac that the core drives over HTTP, as it drives
// linux/agent.py in the Ubuntu VM. KalinoCore is plain Swift and builds on Linux too;
// KalinoMac holds what only a Mac has (ScreenCaptureKit, CGEvent, Accessibility, AppKit, AVFoundation) and is empty
// elsewhere.
import PackageDescription

let package = Package(
    name: "Kalino",
    platforms: [.macOS("15.0")],
    products: [
        .executable(name: "kalino-agent", targets: ["kalino-agent"]),
        .library(name: "KalinoCore", targets: ["KalinoCore"]),
    ],
    dependencies: [
        // libwebp (BSD-3-Clause) packaged for SwiftPM: WebP's lossless writer, which ImageIO lacks
        .package(url: "https://github.com/SDWebImage/libwebp-Xcode", exact: "1.6.0"),
    ],
    targets: [
        .target(name: "KalinoCore"),
        .target(name: "KalinoMac", dependencies: [
            "KalinoCore",
            .product(name: "libwebp", package: "libwebp-Xcode", condition: .when(platforms: [.macOS])),
        ]),
        .executableTarget(name: "kalino-agent", dependencies: ["KalinoCore", "KalinoMac"]),
    ]
)
