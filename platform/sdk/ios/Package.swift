// swift-tools-version: 5.9
import PackageDescription
let package = Package(name: "ArtemisRUM", platforms: [.iOS(.v15), .macOS(.v12)], products: [.library(name: "ArtemisRUMObjC", type: .dynamic, targets: ["ArtemisRUM"]), .library(name: "ArtemisRUM", targets: ["ArtemisRUM"]), .executable(name: "ArtemisRUMCollectorFixture", targets: ["ArtemisRUMCollectorFixture"])], targets: [.target(name: "ArtemisRUM"), .executableTarget(name: "ArtemisRUMCollectorFixture", dependencies: ["ArtemisRUM"]), .testTarget(name: "ArtemisRUMTests", dependencies: ["ArtemisRUM"])])
