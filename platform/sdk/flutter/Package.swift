// swift-tools-version: 5.9
import PackageDescription
let package = Package(name: "ArtemisRUMFlutterHost", platforms: [.iOS(.v15), .macOS(.v12)], products: [.library(name: "ArtemisRUMFlutterHost", targets: ["ArtemisRUMFlutterHost"])], dependencies: [.package(path: "../ios")], targets: [
.target(name: "ArtemisRUMFlutterHost", dependencies: [.product(name: "ArtemisRUM", package: "ios")], path: "ios/artemis_rum/Sources/artemis_rum", exclude: ["ArtemisRumPlugin.swift", "PrivacyInfo.xcprivacy"]),
.testTarget(name: "ArtemisRUMFlutterHostTests", dependencies: ["ArtemisRUMFlutterHost", .product(name: "ArtemisRUM", package: "ios")], path: "test/swift")])
