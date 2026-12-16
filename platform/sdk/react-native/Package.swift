// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "ArtemisRUMReactNative",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "ArtemisRUMReactNative", targets: ["ArtemisRUMReactNative"])],
    dependencies: [.package(path: "../ios")],
    targets: [
        .target(name: "ArtemisRUMReactNative", dependencies: [.product(name: "ArtemisRUM", package: "ios")],
                path: "ios", exclude: ["ARTMReactNativeModule.h", "ARTMReactNativeModule.mm", "ARTMReactNativeHTTPHandler.mm"]),
        .testTarget(name: "ArtemisRUMReactNativeTests", dependencies: ["ArtemisRUMReactNative", .product(name: "ArtemisRUM", package: "ios")], path: "test/swift"),
    ]
)
