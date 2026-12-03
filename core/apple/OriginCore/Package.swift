// swift-tools-version: 6.0
import PackageDescription

// Rust 核心在苹果平台上的包装。OriginCoreFFI.xcframework 和 Sources/OriginCore/origin_core.swift
// 都由 scripts/build-core.sh 生成，不进版本库。
let package = Package(
    name: "OriginCore",
    platforms: [.iOS(.v16), .macOS(.v13)],
    products: [
        .library(name: "OriginCore", targets: ["OriginCore"]),
    ],
    targets: [
        .binaryTarget(name: "OriginCoreFFI", path: "OriginCoreFFI.xcframework"),
        .target(
            name: "OriginCore",
            dependencies: ["OriginCoreFFI"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
    ]
)
