// swift-tools-version: 6.0
import Foundation
import PackageDescription

let nnCoreProfile = ProcessInfo.processInfo.environment["NN_CORE_PROFILE"] ?? "debug"

let package = Package(
    name: "NNRemote",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .library(name: "NNRemoteCore", targets: ["NNRemoteCore"]),
        .executable(name: "NNRemote", targets: ["NNRemote"])
    ],
    targets: [
        .target(
            name: "CNNCore",
            path: "Sources/CNNCore",
            publicHeadersPath: "include"
        ),
        .target(
            name: "NNRemoteCore",
            dependencies: ["CNNCore"],
            path: "Sources/NNRemoteCore",
            linkerSettings: [
                .unsafeFlags([
                    "-L", "../../target/\(nnCoreProfile)",
                    "-lnn_core",
                    // Keep just the two weak telemetry imports optional with a pre-pacing archive.
                    "-Xlinker", "-U", "-Xlinker", "_nn_controller_video_status_v1",
                    "-Xlinker", "-U", "-Xlinker", "_nn_video_trace_point"
                ]),
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("Metal"),
                .linkedFramework("MetalKit"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("AppKit"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration")
            ]
        ),
        .executableTarget(
            name: "NNRemote",
            dependencies: ["NNRemoteCore"],
            path: "Sources/NNRemote"
        ),
        .testTarget(
            name: "NNRemoteTests",
            dependencies: ["NNRemoteCore"],
            path: "Tests/NNRemoteTests"
        )
    ],
    swiftLanguageModes: [.v5]
)
