#if canImport(UIKit)
import UIKit

/// Taps on what the user can press, with the frustration signals the Android SDK
/// sends: rage tap (3+ taps within 1 s and 50 pt) and error tap (a tap followed by
/// an error within 1 s). Requests and errors in the second after a tap are its own.
final class ActionTracker {
    struct Target {
        let name: String
        let type: String
        let clickable: Bool
    }

    final class Pending {
        let target: Target
        let screen: String
        let wall: Date
        let at: CFTimeInterval
        var frustration: String
        var requests = 0
        var errors = 0
        init(target: Target, screen: String, frustration: String) {
            self.target = target
            self.screen = screen
            self.wall = Date()
            self.at = CACurrentMediaTime()
            self.frustration = frustration
        }
    }

    private let telemetry: Telemetry
    private let screens: ScreenTracker
    private let lock = NSLock()
    private var pending: Pending?
    private var recent: [(CFTimeInterval, CGPoint)] = []
    var onTouch: ((String, CGPoint) -> Void)?

    init(telemetry: Telemetry, screens: ScreenTracker) {
        self.telemetry = telemetry
        self.screens = screens
    }

    func start() {
        ActionHooks.tracker = self
        ActionHooks.install()
    }

    fileprivate func handle(_ event: UIEvent) {
        guard event.type == .touches, let touches = event.allTouches, touches.count == 1, let t = touches.first else { return }
        let window = t.window
        let point = t.location(in: window)
        switch t.phase {
        case .began: onTouch?("down", point)
        case .moved: onTouch?("move", point)
        case .ended, .cancelled:
            onTouch?("up", point)
            if t.phase == .ended, let view = t.view { tap(view, at: point) }
        default: break
        }
    }

    private func tap(_ view: UIView, at point: CGPoint) {
        let now = CACurrentMediaTime()
        let target = ActionTracker.target(of: view)
        lock.lock()
        recent.append((now, point))
        recent.removeAll { now - $0.0 > 1 }
        let close = recent.filter { hypot($0.1.x - point.x, $0.1.y - point.y) < 50 }.count
        if close >= 3 {
            recent.removeAll()
            if let p = pending, now - p.at < 1 {
                p.frustration = "rage_tap"
                lock.unlock()
                return
            }
            lock.unlock()
            record(target, frustration: "rage_tap")
            return
        }
        lock.unlock()
        // A tap on nothing pressable is not an action on its own.
        if target.clickable { record(target, frustration: "") }
    }

    private func record(_ target: Target, frustration: String) {
        flush()
        let p = Pending(target: target, screen: screens.currentName(), frustration: frustration)
        lock.lock(); pending = p; lock.unlock()
        screens.actionSeen()
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            guard let self = self else { return }
            self.lock.lock()
            let same = self.pending === p
            self.lock.unlock()
            if same { self.flush() }
        }
    }

    func requestStarted() {
        lock.lock(); defer { lock.unlock() }
        if let p = pending, CACurrentMediaTime() - p.at < 1 { p.requests += 1 }
    }

    func errorSeen() {
        lock.lock(); defer { lock.unlock() }
        if let p = pending, CACurrentMediaTime() - p.at < 1 {
            p.errors += 1
            if p.frustration.isEmpty { p.frustration = "error_tap" }
        }
    }

    func flush() {
        lock.lock()
        let p = pending
        pending = nil
        lock.unlock()
        guard let p = p else { return }
        telemetry.event("action", [
            "action.type": "tap",
            "action.target": p.target.name,
            "action.target_type": p.target.type,
            "action.frustration": p.frustration,
            "action.requests": p.requests,
            "action.errors": p.errors,
            "screen.name": p.screen,
        ], time: p.wall)
    }

    /// The nearest pressable view and its name: accessibility identifier, else its
    /// accessibility label, else a button's own title (redacted), else its class.
    static func target(of hit: UIView) -> Target {
        var v: UIView? = hit
        while let cur = v {
            if isPressable(cur) {
                return Target(name: name(of: cur), type: typeName(cur), clickable: true)
            }
            v = cur.superview
        }
        return Target(name: name(of: hit), type: typeName(hit), clickable: false)
    }

    static func isPressable(_ v: UIView) -> Bool {
        if v is UIControl || v is UITableViewCell || v is UICollectionViewCell { return true }
        if v.accessibilityTraits.contains(.button) || v.accessibilityTraits.contains(.link) { return true }
        return v.gestureRecognizers?.contains { $0 is UITapGestureRecognizer && $0.isEnabled } ?? false
    }

    static func name(of v: UIView) -> String {
        if let id = v.accessibilityIdentifier, !id.isEmpty { return Redact.cut(id, 128) }
        if let label = v.accessibilityLabel, !label.isEmpty { return Redact.text(label, max: 64) }
        if let b = v as? UIButton, let title = b.currentTitle, !title.isEmpty { return Redact.text(title, max: 64) }
        return typeName(v)
    }

    static func typeName(_ v: UIView) -> String {
        let full = NSStringFromClass(type(of: v))
        return String(full.split(separator: ".").last ?? Substring(full))
    }
}

enum ActionHooks {
    static weak var tracker: ActionTracker?
    private static var installed = false

    static func install() {
        guard !installed else { return }
        installed = true
        Swizzle.instance(UIApplication.self, #selector(UIApplication.sendEvent(_:)), #selector(UIApplication.artemis_sendEvent(_:)))
    }
}

extension UIApplication {
    @objc func artemis_sendEvent(_ event: UIEvent) {
        artemis_sendEvent(event)
        ActionHooks.tracker?.handle(event)
    }
}
#endif
