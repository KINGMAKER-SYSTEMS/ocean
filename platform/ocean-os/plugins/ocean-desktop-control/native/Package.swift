// swift-tools-version:5.9
import PackageDescription
import Foundation

// The deskd binary embeds an Info.plist (bundle id + usage strings) so that
// TCC attributes permissions to a stable identity and a microphone/speech
// prompt, if one is ever requested, does not abort the process.
let packageRoot = URL(fileURLWithPath: #filePath).deletingLastPathComponent().path

let package = Package(
    name: "deskd",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "deskd", targets: ["deskd"]),
        .executable(name: "deskd-fixture", targets: ["deskd-fixture"]),
        .executable(name: "deskd-testpost", targets: ["deskd-testpost"]),
    ],
    targets: [
        .executableTarget(
            name: "deskd",
            path: "Sources/deskd",
            linkerSettings: [
                .unsafeFlags([
                    "-Xlinker", "-sectcreate",
                    "-Xlinker", "__TEXT",
                    "-Xlinker", "__info_plist",
                    "-Xlinker", "\(packageRoot)/Support/deskd-Info.plist",
                ]),
                .linkedFramework("AppKit"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("Carbon"),
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("Speech"),
                .linkedFramework("ImageIO"),
            ]
        ),
        .executableTarget(name: "deskd-fixture", path: "Sources/deskd-fixture"),
        .executableTarget(name: "deskd-testpost", path: "Sources/deskd-testpost"),
    ],
    swiftLanguageVersions: [.v5]
)
