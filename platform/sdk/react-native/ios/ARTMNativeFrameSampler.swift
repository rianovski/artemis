#if canImport(UIKit)
import UIKit
import ArtemisRUM

/// Bounded native display callbacks, independent of JS scheduling; not GPU render durations.
@MainActor public final class NativeFrameSampler: NSObject {
    private weak var view: UIView?
    private let host: ReactNativeHost
    private let lease: RUMCaptureLease
    private let label: String
    private let samples: Int
    private var link: CADisplayLink?
    private var previous: CFTimeInterval?
    private var maximum = 0.0, count = 0

    init(view: UIView, host: ReactNativeHost, lease: RUMCaptureLease, label: String, samples: Int) {
        self.view = view; self.host = host; self.lease = lease; self.label = label; self.samples = samples
        super.init()
        let link = CADisplayLink(target: self, selector: #selector(tick(_:)))
        self.link = link
        NotificationCenter.default.addObserver(self, selector: #selector(stop), name: UIApplication.willResignActiveNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(stop), name: UIScene.willDeactivateNotification, object: view.window?.windowScene)
        link.add(to: .main, forMode: .common)
    }
    @objc public func stop() { link?.invalidate(); link = nil; NotificationCenter.default.removeObserver(self) }
    @objc private func tick(_ sender: CADisplayLink) {
        guard link != nil else { return }
        guard view?.window?.windowScene?.activationState == .foregroundActive, UIApplication.shared.applicationState == .active,
              host.client.captureLease() == lease else { stop(); return }
        let timestamp = sender.timestamp
        guard timestamp.isFinite else { previous = nil; return }
        if let previous, timestamp >= previous {
            maximum = max(maximum, (timestamp - previous) * 1000); count += 1
        }
        previous = timestamp
        if count == samples {
            stop()
            let value = maximum, client = host.client, label = label, lease = lease
            Task { await client.addEvent(.vital, name: label, attributes: ["ui.frame_interval_max_ms": .number(value)], lease: lease) }
        }
    }
}

extension ReactNativeHost {
    /// Call with a visible host view. A sample ends on backgrounding or account change.
    @MainActor public func sampleNativeFrames(view: UIView, label: String, samples: Int = 120) -> NativeFrameSampler? {
        guard (2...600).contains(samples), labels.contains(label), metricKeys.contains("ui.frame_interval_max_ms"),
              view.window?.windowScene?.activationState == .foregroundActive, UIApplication.shared.applicationState == .active,
              let lease = client.captureLease() else { return nil }
        return NativeFrameSampler(view: view, host: self, lease: lease, label: label, samples: samples)
    }
}
#endif
