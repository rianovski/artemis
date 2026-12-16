#if canImport(UIKit)
import QuartzCore
import UIKit

/// Screens (UIViewControllers, and SwiftUI views named with `.artemisView`) with time
/// to first draw, time on screen and slow/frozen frames, plus cold and warm starts.
final class ScreenTracker {
    struct View {
        let id: String
        let name: String
        let kind: String
        let started: CFTimeInterval
        let startedWall: Date
        var ttidMs: Int = -1
        var ttfdMs: Int = -1
        var ttfdSource = ""
        var frames = 0
        var slow = 0
        var frozen = 0
        var requests = 0
        var errors = 0
        var actions = 0
    }

    private let telemetry: Telemetry
    private let sdkStart = CACurrentMediaTime()
    private let lock = NSLock()
    private(set) var current: View?
    private var manual = false
    var onChange: (() -> Void)?

    private var link: CADisplayLink?
    private var lastFrame: CFTimeInterval = 0
    private var launchFinished: CFTimeInterval?
    private var coldReported = false
    private var warmFrom: CFTimeInterval?

    init(telemetry: Telemetry) {
        self.telemetry = telemetry
    }

    func start() {
        let nc = NotificationCenter.default
        nc.addObserver(forName: UIApplication.didFinishLaunchingNotification, object: nil, queue: .main) { [weak self] _ in
            self?.launchFinished = CACurrentMediaTime()
        }
        nc.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { [weak self] _ in
            self?.warmFrom = CACurrentMediaTime()
        }
        nc.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            self?.endCurrent()
            self?.stopFrames()
        }
        nc.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.startFrames()
        }
        ScreenHooks.tracker = self
        ScreenHooks.install()
        DispatchQueue.main.async { [weak self] in self?.startFrames() }
    }

    func currentName() -> String {
        lock.lock(); defer { lock.unlock() }
        return current?.name ?? ""
    }

    func currentID() -> String {
        lock.lock(); defer { lock.unlock() }
        return current?.id ?? ""
    }

    // MARK: Screens

    func appeared(_ vc: UIViewController, loadedAt: CFTimeInterval?) {
        guard let name = ScreenTracker.name(of: vc) else { return }
        // A SwiftUI screen named with `.artemisView` stays until a UIKit screen shows.
        if name == "SwiftUI" && manual { return }
        manual = false
        let now = CACurrentMediaTime()
        if currentName() == name { return }
        begin(name: name, kind: "view_controller", started: loadedAt ?? now)
        lock.lock()
        current?.ttidMs = Int(max(0, now - (loadedAt ?? now)) * 1000)
        lock.unlock()
        firstScreenShown(now)
    }

    func startView(_ name: String, kind: String) {
        manual = true
        begin(name: name, kind: kind, started: CACurrentMediaTime())
        lock.lock(); current?.ttidMs = 0; lock.unlock()
        firstScreenShown(CACurrentMediaTime())
    }

    func stopView() {
        manual = false
        endCurrent()
    }

    func reportFullyDrawn() {
        lock.lock(); defer { lock.unlock() }
        guard var v = current, v.ttfdMs < 0 else { return }
        v.ttfdMs = min(30_000, Int((CACurrentMediaTime() - v.started) * 1000))
        v.ttfdSource = "manual"
        current = v
    }

    private func begin(name: String, kind: String, started: CFTimeInterval) {
        endCurrent()
        lock.lock()
        current = View(id: Session.newID(), name: name, kind: kind, started: started, startedWall: Date())
        lock.unlock()
        onChange?()
    }

    func endCurrent() {
        lock.lock()
        let v = current
        current = nil
        lock.unlock()
        guard let v = v else { return }
        let spent = Int((CACurrentMediaTime() - v.started) * 1000)
        telemetry.event("screen.view", [
            "screen.name": v.name,
            "screen.kind": v.kind,
            "view.id": v.id,
            "duration_ms": v.ttidMs >= 0 ? v.ttidMs : nil,
            "ttid_ms": v.ttidMs >= 0 ? v.ttidMs : nil,
            "ttfd_ms": v.ttfdMs >= 0 ? v.ttfdMs : nil,
            "ttfd.source": v.ttfdSource,
            "time_spent_ms": spent,
            "frames.total": v.frames,
            "frames.slow": v.slow,
            "frames.frozen": v.frozen,
            "refresh_rate": UIScreen.main.maximumFramesPerSecond,
            "requests": v.requests,
            "errors": v.errors,
            "actions": v.actions,
        ], time: v.startedWall)
    }

    func requestStarted() { mutate { $0.requests += 1 } }
    func errorSeen() { mutate { $0.errors += 1 } }
    func actionSeen() { mutate { $0.actions += 1 } }

    private func mutate(_ f: (inout View) -> Void) {
        lock.lock(); defer { lock.unlock() }
        if var v = current { f(&v); current = v }
    }

    /// A UIViewController that is a screen of the app: containers, the keyboard and
    /// system sheets are not.
    static func name(of vc: UIViewController) -> String? {
        if vc is UINavigationController || vc is UITabBarController || vc is UISplitViewController || vc is UIPageViewController {
            return nil
        }
        let full = NSStringFromClass(type(of: vc))
        if full.hasPrefix("UIHostingController") || full.contains("HostingController<") { return "SwiftUI" }
        let short = full.split(separator: ".").last.map(String.init) ?? full
        if short.hasPrefix("_") || (short.hasPrefix("UI") && !(vc is UIAlertController)) || short.hasPrefix("SFSafari") {
            return nil
        }
        if vc is UIAlertController { return "Alert" }
        return Redact.cut(short, 128)
    }

    // MARK: Starts

    private func firstScreenShown(_ now: CFTimeInterval) {
        if !coldReported {
            coldReported = true
            let processStart = ProcessInfo.processStartMediaTime()
            // A prewarmed process started long before anyone opened the app.
            let prewarmed = ProcessInfo.processInfo.environment["ActivePrewarm"] == "1"
            let from = (prewarmed ? nil : processStart) ?? launchFinished ?? sdkStart
            telemetry.event("app.start", [
                "start.type": "cold",
                "duration_ms": Int(max(0, now - from) * 1000),
                "phase.process_ms": (prewarmed ? nil : processStart).map { Int(max(0, sdkStart - $0) * 1000) },
                "phase.application_ms": launchFinished.map { Int(max(0, $0 - sdkStart) * 1000) },
                "phase.first_frame_ms": Int(max(0, now - (launchFinished ?? sdkStart)) * 1000),
                "screen.name": currentName(),
            ])
        } else if let warm = warmFrom {
            warmFrom = nil
            telemetry.event("app.start", [
                "start.type": "warm",
                "duration_ms": Int(max(0, now - warm) * 1000),
                "screen.name": currentName(),
            ])
        }
    }

    /// A warm start whose screen did not change: the first frame after foreground.
    private func warmShown(_ now: CFTimeInterval) {
        guard let warm = warmFrom else { return }
        warmFrom = nil
        if current == nil, let top = ScreenTracker.topController(), let name = ScreenTracker.name(of: top) {
            begin(name: name, kind: "view_controller", started: now)
        }
        telemetry.event("app.start", [
            "start.type": "warm",
            "duration_ms": Int(max(0, now - warm) * 1000),
            "screen.name": currentName(),
        ])
    }

    // MARK: Frames

    private func startFrames() {
        guard link == nil else { return }
        let l = CADisplayLink(target: FrameTarget(self), selector: #selector(FrameTarget.tick(_:)))
        l.add(to: .main, forMode: .common)
        link = l
        lastFrame = 0
    }

    private func stopFrames() {
        link?.invalidate()
        link = nil
    }

    fileprivate func frame(_ l: CADisplayLink) {
        let now = l.timestamp
        defer { lastFrame = now }
        if warmFrom != nil { warmShown(CACurrentMediaTime()) }
        guard lastFrame > 0 else { return }
        let gap = now - lastFrame
        let expected = l.targetTimestamp > l.timestamp ? l.targetTimestamp - l.timestamp : 1.0 / Double(max(60, UIScreen.main.maximumFramesPerSecond))
        mutate { v in
            v.frames += 1
            if gap > 0.7 { v.frozen += 1 } else if gap > expected * 1.5 + 0.004 { v.slow += 1 }
        }
    }

    static func topController() -> UIViewController? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let window = scenes.flatMap { $0.windows }.first { $0.isKeyWindow } ?? scenes.first?.windows.first
        var top = window?.rootViewController
        while let next = top?.presentedViewController { top = next }
        if let nav = top as? UINavigationController { top = nav.visibleViewController ?? nav }
        if let tab = top as? UITabBarController { top = tab.selectedViewController ?? tab }
        return top
    }
}

/// CADisplayLink keeps its target strongly; this breaks the cycle.
private final class FrameTarget: NSObject {
    weak var tracker: ScreenTracker?
    init(_ t: ScreenTracker) { tracker = t }
    @objc func tick(_ l: CADisplayLink) { tracker?.frame(l) }
}

/// The UIViewController hooks: when a controller loaded and when it appeared.
enum ScreenHooks {
    static weak var tracker: ScreenTracker?
    private static var installed = false
    static var loadKey: UInt8 = 0

    static func install() {
        guard !installed else { return }
        installed = true
        Swizzle.instance(UIViewController.self, #selector(UIViewController.viewDidLoad), #selector(UIViewController.artemis_viewDidLoad))
        Swizzle.instance(UIViewController.self, #selector(UIViewController.viewDidAppear(_:)), #selector(UIViewController.artemis_viewDidAppear(_:)))
    }
}

extension UIViewController {
    @objc func artemis_viewDidLoad() {
        objc_setAssociatedObject(self, &ScreenHooks.loadKey, NSNumber(value: CACurrentMediaTime()), .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        artemis_viewDidLoad()
    }

    @objc func artemis_viewDidAppear(_ animated: Bool) {
        artemis_viewDidAppear(animated)
        let loaded = (objc_getAssociatedObject(self, &ScreenHooks.loadKey) as? NSNumber)?.doubleValue
        objc_setAssociatedObject(self, &ScreenHooks.loadKey, nil, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        ScreenHooks.tracker?.appeared(self, loadedAt: loaded)
    }
}

extension ProcessInfo {
    /// When the process started, on the CACurrentMediaTime clock.
    static func processStartMediaTime() -> CFTimeInterval? {
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        guard sysctl(&mib, 4, &info, &size, nil, 0) == 0 else { return nil }
        let tv = info.kp_proc.p_starttime
        let started = Double(tv.tv_sec) + Double(tv.tv_usec) / 1_000_000
        let age = Date().timeIntervalSince1970 - started
        guard age >= 0, age < 3600 else { return nil }
        return CACurrentMediaTime() - age
    }
}
#endif
