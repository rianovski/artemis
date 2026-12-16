import Foundation
#if canImport(UIKit)
import UIKit
#endif
import ArtemisAutoStart

/// Called by the C constructor in ArtemisAutoStart when the library is loaded.
@_cdecl("artemis_mobile_auto_start")
public func artemisMobileAutoStart() {
    AutoStart.arm(Bundle.main.infoDictionary ?? [:])
}

/// Starting without code, as Sentry and Datadog do: the app adds the package and
/// sets Info.plist keys. Removing the package and the keys removes the SDK; no
/// source line names it.
///
/// | Key | Value |
/// |---|---|
/// | `ArtemisAppKey` | the app's key from Observability (required; without it nothing starts) |
/// | `ArtemisEndpoint` | the intake address (default: the public intake) |
/// | `ArtemisEnvironment` | `prod`, `staging`, … |
/// | `ArtemisService` | a name of the app's own (the key decides the app on the Mobile page) |
/// | `ArtemisFirstPartyHosts` | hosts whose requests carry `traceparent` (array, or comma-separated) |
/// | `ArtemisTextPrivacy` | `mask_all` (default), `mask_all_inputs`, `mask_sensitive_inputs` |
/// | `ArtemisTrackingConsent` | `NO` for apps that ask first; then `setTrackingConsent(true)` |
/// | `ArtemisDebug` | `YES` to send from Debug builds too (by default only Release builds send) |
/// | `ArtemisAutoStart` | `NO` to start in code with `ArtemisMobile.start` instead |
///
/// An app that calls `ArtemisMobile.start` in `application(_:didFinishLaunchingWithOptions:)`
/// keeps its own configuration: the automatic start comes after it and does nothing.
enum AutoStart {
    /// The public intake; addresses set in Artemis Insight are tried before it.
    static let defaultEndpoint = "https://intake.example.com/artemis/mobile"

    #if DEBUG
    static let debugBuild = true
    #else
    static let debugBuild = false
    #endif

    /// Nil when nothing should start. A Debug build stays quiet unless
    /// `ArtemisDebug` is YES, so the key can sit in Info.plist and a developer's
    /// runs send nothing.
    static func config(_ info: [String: Any], debugBuild: Bool = AutoStart.debugBuild) -> ArtemisConfig? {
        guard !debugBuild || flag(info["ArtemisDebug"]) == true,
              flag(info["ArtemisAutoStart"]) ?? true,
              let key = text(info["ArtemisAppKey"]) else { return nil }
        let name = text(info["ArtemisService"]) ?? text(info["CFBundleName"]).map(slug) ?? "ios-app"
        var config = ArtemisConfig(
            endpoint: text(info["ArtemisEndpoint"]) ?? defaultEndpoint,
            appKey: key,
            serviceName: name,
            version: text(info["CFBundleShortVersionString"]) ?? "",
            environment: text(info["ArtemisEnvironment"]) ?? "",
            build: text(info["ArtemisBuild"]) ?? "",
            firstPartyHosts: Set(list(info["ArtemisFirstPartyHosts"])),
            trackingConsent: flag(info["ArtemisTrackingConsent"]) ?? true
        )
        switch text(info["ArtemisTextPrivacy"])?.lowercased() {
        case "mask_all_inputs": config.textPrivacy = .maskAllInputs
        case "mask_sensitive_inputs": config.textPrivacy = .maskSensitiveInputs
        default: break
        }
        return config
    }

    /// A value as set; empty and an unresolved `$(SETTING)` count as unset.
    static func text(_ value: Any?) -> String? {
        guard let s = (value as? String)?.trimmingCharacters(in: .whitespacesAndNewlines),
              !s.isEmpty, !s.hasPrefix("$(") else { return nil }
        return s
    }

    static func flag(_ value: Any?) -> Bool? {
        if let b = value as? Bool { return b }
        if let n = value as? NSNumber { return n.boolValue }
        switch text(value)?.lowercased() {
        case "yes", "true", "1": return true
        case "no", "false", "0": return false
        default: return nil
        }
    }

    static func list(_ value: Any?) -> [String] {
        let items = (value as? [Any])?.compactMap { text($0) } ?? (text(value)?.split(separator: ",").map(String.init) ?? [])
        return items.map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }

    static func slug(_ name: String) -> String {
        let s = name.lowercased().map { $0.isLetter || $0.isNumber ? $0 : "-" }
        return String(s).split(separator: "-").joined(separator: "-")
    }

    private static let lock = NSLock()
    private static var pending: ArtemisConfig?
    private static var observer: NSObjectProtocol?

    /// The Info.plist configuration, once: the first call that needs the SDK takes it.
    static func take() -> ArtemisConfig? {
        lock.lock(); defer { lock.unlock() }
        let c = pending
        pending = nil
        return c
    }

    static func cancel() { _ = take() }

    private static var armed = false

    /// Runs once however often it is called: the C constructor (SPM, dynamic pods) and
    /// the Objective-C `+load` (static pods, where the constructor is dropped) may both run.
    static func arm(_ info: [String: Any]) {
        #if canImport(UIKit) && !os(watchOS)
        lock.lock()
        if armed { lock.unlock(); return }
        armed = true
        lock.unlock()
        guard let config = config(info) else { return }
        lock.lock(); pending = config; lock.unlock()
        // UIApplication does not exist yet: start once launching is done unless
        // the app started it, or called it, before then.
        observer = NotificationCenter.default.addObserver(forName: UIApplication.didFinishLaunchingNotification, object: nil, queue: .main) { _ in
            if let o = observer { NotificationCenter.default.removeObserver(o) }
            observer = nil
            if let c = take() { ArtemisMobile.start(c) }
        }
        #endif
    }
}
