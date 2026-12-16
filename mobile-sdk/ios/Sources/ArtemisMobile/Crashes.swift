#if canImport(UIKit)
import Darwin
import Foundation
import UIKit

/// Crashes are written to disk while the app dies and sent on the next launch under
/// the session that crashed: an uncaught NSException with its stack, or a fatal
/// signal (a Swift runtime trap, a bad access) with the frames `backtrace` finds.
/// A main thread that does not answer for 5 s is reported as an ANR (a hang), and
/// how long it stayed blocked as a freeze.
final class CrashReporter {
    private let telemetry: Telemetry
    private let dir: URL
    private let screen: () -> String
    private let flush: () -> Void

    init(telemetry: Telemetry, dir: URL, screen: @escaping () -> String, flush: @escaping () -> Void) {
        self.telemetry = telemetry
        self.dir = dir
        self.screen = screen
        self.flush = flush
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    private var signalFile: URL { dir.appendingPathComponent("signal.crash") }
    private var exceptionFile: URL { dir.appendingPathComponent("exception.json") }

    func install() {
        CrashState.reporter = self
        CrashState.prepare(path: signalFile.path)
        CrashState.prepare(images: BinaryImages.section())
        CrashState.previousException = NSGetUncaughtExceptionHandler()
        NSSetUncaughtExceptionHandler { exception in CrashState.reporter?.caught(exception) }
        for sig in CrashState.signals {
            var action = sigaction()
            action.__sigaction_u.__sa_sigaction = { sig, _, _ in CrashState.onSignal(sig) }
            action.sa_flags = SA_SIGINFO
            sigemptyset(&action.sa_mask)
            var old = sigaction()
            sigaction(sig, &action, &old)
            CrashState.keep(sig, old)
        }
        let nc = NotificationCenter.default
        nc.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { _ in CrashState.inBackground = true }
        nc.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { _ in CrashState.inBackground = false }
        sendPending()
        startWatchdog()
    }

    /// Where the next crash says it happened.
    func remember(session: String, screen: String) {
        CrashState.update(header: "session=\(session)\nscreen=\(Redact.cut(screen, 128))\n")
    }

    fileprivate func caught(_ e: NSException) {
        CrashState.exceptionWritten = true
        let j: [String: Any] = [
            "type": e.name.rawValue,
            "message": Redact.text(e.reason, max: 1024),
            "stack": CrashReporter.withImages(e.callStackSymbols.joined(separator: "\n"), CrashState.imagesText),
            "session": CrashState.currentSession,
            "screen": screen(),
            "time": Date().timeIntervalSince1970,
            "context": CrashReporter.parseContext(CrashState.contextText),
        ]
        if let data = try? JSONSerialization.data(withJSONObject: j) { try? data.write(to: exceptionFile, options: .atomic) }
        flush()
        CrashState.previousException?(e)
    }

    private func sendPending() {
        let fm = FileManager.default
        if let data = try? Data(contentsOf: exceptionFile),
           let j = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
            telemetry.event("app.crash", [
                "exception.type": j["type"] as? String,
                "exception.message": j["message"] as? String,
                "exception.stacktrace": j["stack"] as? String,
                "screen.name": j["screen"] as? String,
                "thread.name": "main",
                "crash.kind": "exception",
            ], time: Date(timeIntervalSince1970: j["time"] as? Double ?? Date().timeIntervalSince1970),
               sessionID: (j["session"] as? String).flatMap { $0.isEmpty ? nil : $0 },
               context: j["context"] as? [String: String])
            try? fm.removeItem(at: exceptionFile)
            try? fm.removeItem(at: signalFile)
        } else if let text = try? String(contentsOf: signalFile, encoding: .utf8), !text.isEmpty {
            let crash = CrashReporter.parseSignal(text)
            let when = (try? fm.attributesOfItem(atPath: signalFile.path)[.modificationDate] as? Date) ?? Date()
            telemetry.event("app.crash", [
                "exception.type": crash.type,
                "exception.message": crash.message,
                "exception.stacktrace": CrashReporter.withImages(crash.stack, crash.images),
                "screen.name": crash.screen,
                "crash.kind": "signal",
            ], time: when, sessionID: crash.session.isEmpty ? nil : crash.session, context: crash.context.isEmpty ? nil : crash.context)
            try? fm.removeItem(at: signalFile)
        }
    }

    struct SignalCrash: Equatable { let session: String; let screen: String; let type: String; let message: String; let stack: String; var context: [String: String] = [:]; var images = "" }

    /// A stack redacted and cut to fit, then the app's binary images, which are
    /// never cut: without them the server cannot symbolicate any frame.
    static func withImages(_ stack: String, _ images: String, max: Int = 16_384) -> String {
        let frames = Redact.text(stack, max: Swift.max(1024, max - images.utf8.count - 1))
        return images.isEmpty ? frames : frames + "\n" + images
    }

    /// The run's globals as the header keeps them (`g.<key>=<value>` lines).
    static func parseContext(_ text: String) -> [String: String] {
        var out: [String: String] = [:]
        for line in text.split(separator: "\n", omittingEmptySubsequences: true) where line.hasPrefix("g.") {
            let body = line.dropFirst(2)
            guard let eq = body.firstIndex(of: "=") else { continue }
            let key = String(body[..<eq]), value = String(body[body.index(after: eq)...])
            if !key.isEmpty && !value.isEmpty { out[key] = value }
        }
        return out
    }

    /// What the signal handler wrote: header lines (session, screen, the run's
    /// globals), `signal=N`, then the frames.
    static func parseSignal(_ text: String) -> SignalCrash {
        var session = "", screen = "", number = 0
        var frames: [String] = []
        var images: [String] = []
        var inImages = false
        var context: [String: String] = [:]
        for line in text.split(separator: "\n", omittingEmptySubsequences: true) {
            if line == "Binary Images:" { inImages = true; images.append(String(line)) }
            else if inImages { images.append(String(line)) }
            else if line.hasPrefix("session=") { session = String(line.dropFirst(8)) }
            else if line.hasPrefix("screen=") { screen = String(line.dropFirst(7)) }
            else if line.hasPrefix("g.") { context.merge(parseContext(String(line))) { $1 } }
            else if line.hasPrefix("signal=") { number = Int(line.dropFirst(7)) ?? 0 }
            else { frames.append(String(line)) }
        }
        let names = [SIGABRT: "SIGABRT", SIGSEGV: "SIGSEGV", SIGBUS: "SIGBUS", SIGILL: "SIGILL", SIGFPE: "SIGFPE", SIGTRAP: "SIGTRAP"]
        let type = names[Int32(number)] ?? "SIG\(number)"
        let message = type == "SIGTRAP" ? "Swift runtime trap (force unwrap, out of range, fatalError...)"
            : type == "SIGSEGV" || type == "SIGBUS" ? "Bad memory access" : "Fatal signal \(type)"
        // The first frames are the handler itself.
        let stack = frames.drop { $0.contains("CrashState") || $0.contains("_sigtramp") }.joined(separator: "\n")
        let imageText = images.count > 1 ? images.joined(separator: "\n") + "\n" : ""
        return SignalCrash(session: session, screen: screen, type: type, message: message, stack: stack, context: context, images: imageText)
    }

    // MARK: Hangs

    private func startWatchdog() {
        let t = Thread { [weak self] in
            while true {
                guard let self = self else { return }
                let answered = Atomic()
                let posted = CACurrentMediaTime()
                DispatchQueue.main.async { answered.set() }
                Thread.sleep(forTimeInterval: 5)
                if answered.value { continue }
                if CrashState.inBackground { continue }
                let screen = CrashState.currentScreen
                self.telemetry.event("app.anr", [
                    "exception.type": "ApplicationNotResponding",
                    "exception.message": "Main thread blocked for at least 5 s",
                    "screen.name": screen,
                    "anr.source": "watchdog",
                ])
                while !answered.value { Thread.sleep(forTimeInterval: 0.5) }
                self.telemetry.event("app.freeze", [
                    "duration_ms": Int((CACurrentMediaTime() - posted) * 1000),
                    "screen.name": screen,
                ])
            }
        }
        t.name = "artemis-hang"
        t.qualityOfService = .utility
        t.start()
    }
}

private final class Atomic {
    private let lock = NSLock()
    private var flag = false
    func set() { lock.lock(); flag = true; lock.unlock() }
    var value: Bool { lock.lock(); defer { lock.unlock() }; return flag }
}

typealias SigAction = sigaction

/// State the signal handler reads. A handler may only call async-signal-safe
/// functions, so the path and header are C buffers prepared ahead of time.
enum CrashState {
    static weak var reporter: CrashReporter?
    static var previousException: (@convention(c) (NSException) -> Void)?
    static let signals: [Int32] = [SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP]
    static var exceptionWritten = false
    static var inBackground = false
    static var currentSession = ""
    static var currentScreen = ""

    private static var path = [CChar](repeating: 0, count: 1024)
    /// Bytes kept for the run's globals in the crash header.
    static let contextCapacity = 3500
    private static var header = [CChar](repeating: 0, count: 4096)
    private static var headerLength = 0
    private static var lock = NSLock()
    private static var place = ""
    private(set) static var contextText = ""
    private static var frames = [UnsafeMutableRawPointer?](repeating: nil, count: 128)
    private static var images = [CChar](repeating: 0, count: 4096)
    private static var imagesLength = 0
    private(set) static var imagesText = ""

    /// The binary images section, written after the frames (see `BinaryImages`).
    static func prepare(images text: String) {
        var bytes = Array(text.utf8)
        if bytes.count > images.count - 1, let cut = bytes[..<(images.count - 1)].lastIndex(of: 10) {
            bytes = Array(bytes[...cut])
        }
        imagesLength = 0
        for (i, b) in bytes.enumerated() where i < images.count - 1 { images[i] = CChar(bitPattern: b) }
        imagesText = String(decoding: bytes, as: UTF8.self)
        imagesLength = min(bytes.count, images.count - 1)
    }

    static func prepare(path p: String) {
        let c = Array(p.utf8CString.prefix(1023))
        for (i, ch) in c.enumerated() { path[i] = ch }
    }

    static func update(header text: String) {
        lock.lock(); defer { lock.unlock() }
        let lines = text.split(separator: "\n")
        for l in lines {
            if l.hasPrefix("session=") { currentSession = String(l.dropFirst(8)) }
            if l.hasPrefix("screen=") { currentScreen = String(l.dropFirst(7)) }
        }
        place = text
        fillHeader()
    }

    /// The run's user, place, attributes and flags, for the crash line.
    static func update(context text: String) {
        lock.lock(); defer { lock.unlock() }
        contextText = text
        fillHeader()
    }

    /// Fills the header buffer the handler writes as it is. The length is set to 0
    /// first, so a crash while this runs writes no half-filled header.
    private static func fillHeader() {
        let bytes = Array((place + contextText).utf8.prefix(header.count - 1))
        headerLength = 0
        for (i, b) in bytes.enumerated() { header[i] = CChar(bitPattern: b) }
        headerLength = bytes.count
    }

    static func onSignal(_ sig: Int32) {
        if !exceptionWritten {
            let fd = path.withUnsafeBufferPointer { open($0.baseAddress!, O_WRONLY | O_CREAT | O_TRUNC, 0o644) }
            if fd >= 0 {
                _ = header.withUnsafeBufferPointer { write(fd, $0.baseAddress, headerLength) }
                // "signal=N\n" written by hand: no formatting function is safe here.
                var k = 0
                for ch: CChar in [115, 105, 103, 110, 97, 108, 61] { line[k] = ch; k += 1 }
                var n = Int(sig), i = 0
                repeat { digits[i] = CChar(48 + n % 10); n /= 10; i += 1 } while n > 0 && i < 11
                while i > 0 { i -= 1; line[k] = digits[i]; k += 1 }
                line[k] = 10; k += 1
                _ = line.withUnsafeBufferPointer { write(fd, $0.baseAddress, k) }
                let count = frames.withUnsafeMutableBufferPointer { backtrace($0.baseAddress, 128) }
                frames.withUnsafeBufferPointer { backtrace_symbols_fd($0.baseAddress, count, fd) }
                if imagesLength > 0 { _ = images.withUnsafeBufferPointer { write(fd, $0.baseAddress, imagesLength) } }
                close(fd)
            }
        }
        // Hand the signal back so the system's own crash report is made as before.
        if sig >= 0 && sig < 32 && hasPrevious[Int(sig)] {
            var old = previousActions[Int(sig)]
            _ = sigaction(sig, &old, nil)
        } else {
            signal(sig, SIG_DFL)
        }
        raise(sig)
    }

    static func keep(_ sig: Int32, _ old: sigaction) {
        guard sig >= 0 && sig < 32 else { return }
        previousActions[Int(sig)] = old
        hasPrevious[Int(sig)] = true
    }

    private static var line = [CChar](repeating: 0, count: 32)
    private static var digits = [CChar](repeating: 0, count: 12)
    private static var previousActions = [SigAction](repeating: SigAction(), count: 32)
    private static var hasPrevious = [Bool](repeating: false, count: 32)
}
#endif
