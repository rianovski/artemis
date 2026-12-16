#if canImport(UIKit)
import UIKit

/// The session replay: a full snapshot when a screen starts, then only what changed,
/// checked every 300 ms; touches in between. A segment is cut every 10 s (or past
/// 150 KB, or on a screen change) and goes through the same disk queue as everything
/// else, so a replay survives a lost network.
final class ReplayRecorder {
    private let capturer: Capturer
    private let touchPrivacy: TouchPrivacy
    private let sessionID: () -> String
    private let enabled: () -> Bool
    private let viewInfo: () -> (String, String)
    private let sink: (Data) -> Void

    private var timer: Timer?
    private var last: [Wireframe] = []
    private var records: [[String: Any]] = []
    private var bytes = 0
    private var segmentStart: Int64 = 0
    private var segmentSession = ""
    private var seq = 0
    private var viewport = (w: 0, h: 0, d: 1.0)
    private var lastMove: CFTimeInterval = 0
    private var resourcesSession = ""

    init(privacy: ReplayPrivacy, touchPrivacy: TouchPrivacy, sessionID: @escaping () -> String, enabled: @escaping () -> Bool,
         viewInfo: @escaping () -> (String, String), sink: @escaping (Data) -> Void) {
        capturer = Capturer(privacy: privacy)
        self.touchPrivacy = touchPrivacy
        self.sessionID = sessionID
        self.enabled = enabled
        self.viewInfo = viewInfo
        self.sink = sink
    }

    /// Remote config can mask every text; the image rule stays as built.
    func setTextPrivacy(_ text: TextPrivacy) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.capturer.privacy = ReplayPrivacy(text: text, image: self.capturer.privacy.image)
        }
    }

    func start() {
        let nc = NotificationCenter.default
        nc.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in self?.resume() }
        nc.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.capture()
            self?.pause()
            self?.flush()
        }
        DispatchQueue.main.async { [weak self] in
            if UIApplication.shared.applicationState == .active { self?.resume() }
        }
    }

    private func resume() {
        guard timer == nil else { return }
        last = []
        timer = Timer.scheduledTimer(withTimeInterval: 0.3, repeats: true) { [weak self] _ in self?.capture() }
        capture()
    }

    private func pause() {
        timer?.invalidate()
        timer = nil
    }

    /// A new screen starts a new segment, so each starts with a full snapshot.
    func viewChanged() {
        DispatchQueue.main.async { [weak self] in
            self?.flush()
            self?.last = []
            self?.capture()
        }
    }

    private static func now() -> Int64 { Int64(Date().timeIntervalSince1970 * 1000) }

    private func keyWindow() -> UIWindow? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.filter { $0.activationState == .foregroundActive }
        return scenes.flatMap { $0.windows }.first { $0.isKeyWindow }
    }

    private func capture() {
        guard enabled(), let window = keyWindow() else { return }
        let sid = sessionID()
        if sid != resourcesSession { capturer.resetSession(); resourcesSession = sid }
        if sid != segmentSession && !records.isEmpty { flush() }
        let frames = capturer.capture(window)
        let t = ReplayRecorder.now()
        let scale = Double(window.screen.scale)
        let vp = (w: Int(window.bounds.width * window.screen.scale), h: Int(window.bounds.height * window.screen.scale), d: scale)
        if vp != viewport {
            viewport = vp
            add(["t": t, "k": "viewport", "w": vp.w, "h": vp.h, "d": vp.d])
            last = []
        }
        if last.isEmpty || records.isEmpty {
            add(["t": t, "k": "full", "wf": frames.map { $0.json() }])
        } else {
            let d = Diff.of(last, frames)
            if !d.empty {
                var o: [String: Any] = ["t": t, "k": "inc"]
                if !d.added.isEmpty { o["add"] = d.added.map { $0.json() } }
                if !d.updated.isEmpty { o["upd"] = d.updated.map { $0.json() } }
                if !d.removed.isEmpty { o["rem"] = d.removed }
                if let ord = d.order { o["ord"] = ord }
                add(o)
            }
        }
        last = frames
        if t - segmentStart > 10_000 || bytes > 150_000 { flush() }
    }

    /// Touches in window points, turned into the replay's pixels; moves at most every 50 ms.
    func touch(_ phase: String, _ point: CGPoint) {
        guard enabled(), touchPrivacy == .show, timer != nil else { return }
        if phase == "move" {
            let now = CACurrentMediaTime()
            if now - lastMove < 0.05 { return }
            lastMove = now
        }
        let s = viewport.d
        add(["t": ReplayRecorder.now(), "k": "touch", "a": phase, "x": Int(Double(point.x) * s), "y": Int(Double(point.y) * s)])
    }

    private func add(_ o: [String: Any]) {
        if records.isEmpty {
            segmentStart = (o["t"] as? Int64) ?? ReplayRecorder.now()
            segmentSession = sessionID()
            // Every segment opens with the viewport, so it plays on its own.
            if (o["k"] as? String) != "viewport" && viewport.w > 0 {
                records.append(["t": segmentStart, "k": "viewport", "w": viewport.w, "h": viewport.h, "d": viewport.d])
            }
            // A segment needs a full snapshot to start from.
            if (o["k"] as? String) != "full" { last = [] }
        }
        records.append(o)
        bytes += (try? JSONSerialization.data(withJSONObject: o).count) ?? 0
    }

    /// Sends the open segment (screen change, background, size and time limits, crashes).
    func flush() {
        guard !records.isEmpty else { return }
        let (view, screen) = viewInfo()
        var seg: [String: Any] = [
            "session_id": segmentSession,
            "view_id": view,
            "screen": screen,
            "seq": seq,
            "start": segmentStart,
            "end": ReplayRecorder.now(),
            "records": records,
        ]
        seq += 1
        var res: [String: String] = [:]
        var resBytes = 0
        var sent: [String] = []
        for (hash, data) in capturer.newResources {
            if resBytes + data.count > 64 * 1024 { break }
            res[hash] = data.base64EncodedString()
            resBytes += data.count
            sent.append(hash)
        }
        capturer.resourcesSent(sent)
        if !res.isEmpty { seg["resources"] = res }
        if let data = try? JSONSerialization.data(withJSONObject: seg) { sink(data) }
        records.removeAll()
        bytes = 0
        last = []
    }
}
#endif
