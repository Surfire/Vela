// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "VelaHost",
    defaultLocalization: "en",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .library(name: "VelaHostCore", targets: ["VelaHostCore"]),
        .executable(name: "vela-host", targets: ["VelaHostApp"])
    ],
    targets: [
        .target(
            name: "CVelaCore",
            path: "Sources/CVelaCore",
            publicHeadersPath: "include",
            cSettings: [
                .headerSearchPath("include")
            ],
            linkerSettings: [
                .unsafeFlags(["-L", "Sources/CVelaCore/lib", "-lvela_ffi"]),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("Foundation"),
                .linkedFramework("Security")
            ]
        ),
        .target(
            name: "VelaHostCore",
            dependencies: ["CVelaCore"],
            path: "Sources/VelaHostCore",
            resources: [
                .process("Resources")
            ],
            linkerSettings: [
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AudioToolbox"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("IOSurface"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("AppKit"),
                .linkedFramework("Carbon"),
                .linkedFramework("ImageIO"),
                .linkedFramework("IOKit"),
                .linkedFramework("IOUSBHost"),
                .linkedFramework("GameController"),
                .linkedFramework("CoreHaptics"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("UniformTypeIdentifiers"),
                .linkedFramework("UserNotifications")
            ]
        ),
        .executableTarget(
            name: "VelaHostApp",
            dependencies: ["VelaHostCore"],
            path: "Sources/VelaHostApp",
            resources: [
                .process("Resources")
            ],
            linkerSettings: [
                .linkedFramework("AVFoundation")
            ]
        ),
        .testTarget(
            name: "VelaHostCoreTests",
            dependencies: ["VelaHostCore"],
            path: "Tests/VelaHostCoreTests"
        )
    ]
)
