// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "ArtemisMobile",
    platforms: [.iOS(.v13), .macOS(.v10_15)],
    products: [
        .library(name: "ArtemisMobile", targets: ["ArtemisMobile"]),
    ],
    targets: [
        // A C constructor runs when the library loads and starts the SDK from
        // Info.plist; Swift has no load hook of its own.
        .target(name: "ArtemisAutoStart", path: "Sources/ArtemisAutoStart"),
        .target(name: "ArtemisMobile", dependencies: ["ArtemisAutoStart"], path: "Sources/ArtemisMobile"),
        .testTarget(name: "ArtemisMobileTests", dependencies: ["ArtemisMobile"], path: "Tests/ArtemisMobileTests"),
    ],
    swiftLanguageVersions: [.v5]
)
