import Foundation

/// Only requests explicitly sent through this instance are instrumented. No protocol registration or swizzling.
public final class InstrumentedURLSession: @unchecked Sendable {
    private let client: RUMClient
    private let session: URLSession
    public init(client: RUMClient, session: URLSession) { self.client = client; self.session = session }
    public func data(for original: URLRequest) async throws -> (Data, URLResponse) {
        try await data(for: original, lease: client.captureLease())
    }
    /// Use a lease captured by the originating runtime before asynchronous native dispatch.
    public func data(for original: URLRequest, lease: RUMCaptureLease?) async throws -> (Data, URLResponse) {
        let (accepted, generation, traceAllowed) = await client.networkContext(host: original.url?.host, lease: lease)
        let enabled = accepted && client.captureLease() == lease
        var request = original
        let trace = enabled && traceAllowed && original.url?.scheme == "https" ? randomID() : nil
        let span = trace == nil ? nil : String(randomID().prefix(16))
        if let trace, let span, original.value(forHTTPHeaderField: "traceparent") == nil {
            request.setValue("00-\(trace)-\(span)-01", forHTTPHeaderField: "traceparent")
        }
        let injected = original.value(forHTTPHeaderField: "traceparent") == nil && trace != nil
        let start = ProcessInfo.processInfo.systemUptime
        do {
            let result = try await session.data(for: request, delegate: TraceRedirect(stripInjected: injected))
            if enabled { await client.networkCompleted(lease: lease, generation: generation, duration: (ProcessInfo.processInfo.systemUptime - start) * 1000, status: (result.1 as? HTTPURLResponse)?.statusCode, trace: injected ? trace : nil, span: injected ? span : nil) }
            return result
        } catch {
            if enabled { await client.networkCompleted(lease: lease, generation: generation, duration: (ProcessInfo.processInfo.systemUptime - start) * 1000, status: nil, trace: injected ? trace : nil, span: injected ? span : nil) }
            throw error
        }
    }
}

#if canImport(UIKit)
import UIKit
/// Retain for the observed scene lifetime. Invoke startView with an application-owned route pattern.
// Constructed exclusively by the main-actor observer. NotificationCenter removal is thread-safe;
// tokens are immutable after construction and can be released on any executor.
private final class NotificationTokens: @unchecked Sendable {
    let center: NotificationCenter
    var observers: [NSObjectProtocol] = []
    init(center: NotificationCenter) { self.center = center }
    deinit { for observer in observers { center.removeObserver(observer) } }
}
@MainActor public final class UIKitLifecycleObserver {
    private let tokens: NotificationTokens
    private let client: RUMClient
    public convenience init(client: RUMClient, center: NotificationCenter = .default) {
        self.init(client: client, center: center, dispatch: { operation in Task { await operation() } })
    }
    init(client: RUMClient, center: NotificationCenter, dispatch: @escaping @Sendable (@escaping @Sendable () async -> Void) -> Void) {
        self.client = client; tokens = NotificationTokens(center: center)
        let pairs: [(Notification.Name, String)] = [(UIApplication.didBecomeActiveNotification, "active"), (UIApplication.willResignActiveNotification, "inactive"), (UIApplication.didEnterBackgroundNotification, "background"), (UIApplication.willEnterForegroundNotification, "foreground")]
        for (notification, label) in pairs {
            tokens.observers.append(center.addObserver(forName: notification, object: nil, queue: .main) { _ in
                guard let lease = client.captureLease() else { return }
                dispatch { await client.callbackEvent(lease, kind: .lifecycle, name: label, attributes: ["provenance": .string("UIApplication_notification")]); if label == "background" { await client.flush(ifCurrent: lease) } }
            })
        }
    }
}

/// Measures observed display-link callback intervals while explicitly running in foreground.
/// This is a callback-delay signal, not OS hang/crash detection or GPU render timing.
@MainActor public final class DisplayLinkMonitor: NSObject {
    private let client: RUMClient
    private var link: CADisplayLink?
    private var last: CFTimeInterval?
    private var samples = 0, delayed = 0
    private var maximum: Double = 0
    private var lease: RUMCaptureLease?
    public init(client: RUMClient) { self.client = client }
    public func start() {
        guard link == nil else { return }; last = nil
        let link = CADisplayLink(target: DisplayLinkProxy(owner: self), selector: #selector(DisplayLinkProxy.tick(_:))); link.add(to: .main, forMode: .common); self.link = link
    }
    public func stop() {
        link?.invalidate(); link = nil; last = nil
        if samples > 0 { emit() }
    }
    fileprivate func tick(_ link: CADisplayLink) {
        let current = client.captureLease()
        if current != lease { last = nil; samples = 0; delayed = 0; maximum = 0; lease = current }
        guard current != nil else { return }
        defer { last = link.timestamp }
        guard let last else { return }
        let delta = link.timestamp - last
        samples += 1; maximum = max(maximum, delta * 1000)
        if delta > max(link.duration, link.targetTimestamp - link.timestamp) * 1.5 { delayed += 1 }
        if samples >= 120 { emit() }
    }
    private func emit() {
        guard let lease else { return }
        let attributes: [String: Attribute] = ["samples": .number(Double(samples)), "delayed_callbacks": .number(Double(delayed)), "max_interval_ms": .number(maximum), "provenance": .string("CADisplayLink_callback_interval")]
        samples = 0; delayed = 0; maximum = 0
        Task { await client.callbackEvent(lease, kind: .vital, name: "display_callback_intervals", attributes: attributes) }
    }
}
@MainActor private final class DisplayLinkProxy: NSObject {
    weak var owner: DisplayLinkMonitor?
    init(owner: DisplayLinkMonitor) { self.owner = owner }
    @objc func tick(_ link: CADisplayLink) {
        guard let owner else { link.invalidate(); return }
        owner.tick(link)
    }
}

#endif

#if canImport(SwiftUI) && canImport(UIKit)
import SwiftUI
public extension View {
    /// Record an application-owned screen label on appearance. No SwiftUI tree or text inspection.
    func artemisScreen(_ safeRoute: String, client: RUMClient) -> some View {
        onAppear {
            guard let lease = client.captureLease() else { return }
            Task { await client.addEvent(.view, name: safeRoute, lease: lease) }
        }
    }
}
#endif

private final class TraceRedirect: NSObject, URLSessionTaskDelegate {
    let stripInjected: Bool
    init(stripInjected: Bool) { self.stripInjected = stripInjected }
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        var safe = request
        if stripInjected { safe.setValue(nil, forHTTPHeaderField: "traceparent") }
        completionHandler(safe)
    }
}
