// swift-tools-version: 6.0
import Foundation
import PackageDescription

let nnIosTarget = ProcessInfo.processInfo.environment["NN_IOS_RUST_TARGET"] ?? "aarch64-apple-ios-sim"
let nnIosProfile = ProcessInfo.processInfo.environment["NN_IOS_PROFILE"] ?? "debug"

let package = Package(
    name: "NNRemoteIOS",
    platforms: [
        .iOS(.v17)
    ],
    products: [
        .library(name: "NNRemoteIOSCore", targets: ["NNRemoteIOSCore"]),
        .library(name: "NNRemoteIOSApp", targets: ["NNRemoteIOSApp"])
    ],
    targets: [
        .target(
            name: "CNNCore",
            path: "Sources/CNNCore",
            publicHeadersPath: "include"
        ),
        .target(
            name: "NNRemoteIOSCore",
            dependencies: ["CNNCore"],
            path: "Sources/NNRemoteIOSCore",
            linkerSettings: [
                .unsafeFlags([
                    "-L", "../../target/\(nnIosTarget)/\(nnIosProfile)",
                    "-lnn_core"
                ]),
                .linkedLibrary("resolv"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("Metal"),
                .linkedFramework("MetalKit"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("ReplayKit"),
                .linkedFramework("UIKit"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration")
            ]
        ),
        .target(
            name: "NNRemoteIOSApp",
            dependencies: ["NNRemoteIOSCore"],
            path: "Sources/NNRemoteIOSApp"
        )
    ],
    swiftLanguageModes: [.v5]
)
