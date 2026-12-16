import ArtemisMobile
import Foundation
import React

/// React Native has one view controller, so the SDK sees one screen: the app's navigator
/// names each screen through `startView`. JavaScript errors come with their own stack.
@objc(ArtemisMobileReactNative)
final class ArtemisMobileReactNative: NSObject {
    @objc static func requiresMainQueueSetup() -> Bool { false }

    /// Screen calls go to the main queue, where the SDK's screen tracking runs.
    @objc func startView(_ name: String) {
        DispatchQueue.main.async { ArtemisMobile.startView(name) }
    }

    @objc func stopView() {
        DispatchQueue.main.async { ArtemisMobile.stopView() }
    }

    @objc func reportFullyDrawn() {
        DispatchQueue.main.async { ArtemisMobile.reportFullyDrawn() }
    }

    @objc func setUser(_ userId: String?, name: String?, email: String?, attributes: NSDictionary?) {
        ArtemisMobile.setUser(id: userId, name: name, email: email, attributes: Self.strings(attributes))
    }

    @objc func clearUser() { ArtemisMobile.clearUser() }

    @objc func setAttribute(_ key: String, value: String?) { ArtemisMobile.setAttribute(key, value) }

    @objc func setFeatureFlag(_ name: String, value: String?) { ArtemisMobile.setFeatureFlag(name, value) }

    @objc func clearFeatureFlags() { ArtemisMobile.clearFeatureFlags() }

    @objc func setTrackingConsent(_ granted: Bool) { ArtemisMobile.setTrackingConsent(granted) }

    @objc func addError(_ type: String, message: String, stack: String, attributes: NSDictionary?) {
        ArtemisMobile.addError(type: type, message: message, stack: stack, attributes: Self.values(attributes))
    }

    /// Synchronous on the JavaScript thread: the error is on disk before React Native's own
    /// handler ends the app.
    @objc func addFatalError(_ type: String, message: String, stack: String, attributes: NSDictionary?) -> Any? {
        ArtemisMobile.addError(type: type, message: message, stack: stack, attributes: Self.values(attributes))
        ArtemisMobile.flush()
        return nil
    }

    @objc func event(_ name: String, attributes: NSDictionary?) {
        ArtemisMobile.event(name, attributes: Self.values(attributes))
    }

    @objc func flush() { ArtemisMobile.flush() }

    @objc func sessionId(_ resolve: RCTPromiseResolveBlock, reject: RCTPromiseRejectBlock) {
        resolve(ArtemisMobile.sessionID)
    }

    /// JSON values from JavaScript; nulls are dropped.
    private static func values(_ d: NSDictionary?) -> [String: Any] {
        var out: [String: Any] = [:]
        for case let (key as String, value) in d ?? [:] where !(value is NSNull) { out[key] = value }
        return out
    }

    private static func strings(_ d: NSDictionary?) -> [String: String?] {
        var out: [String: String?] = [:]
        for case let (key as String, value) in d ?? [:] { out[key] = value as? String }
        return out
    }
}
