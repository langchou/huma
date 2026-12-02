// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "HumaBar",
    platforms: [
        .macOS(.v13),
    ],
    products: [
        .executable(name: "Huma", targets: ["HumaBar"]),
    ],
    targets: [
        .executableTarget(
            name: "HumaBar",
            path: "Sources/HumaBar",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("CoreGraphics"),
            ]
        ),
    ]
)
