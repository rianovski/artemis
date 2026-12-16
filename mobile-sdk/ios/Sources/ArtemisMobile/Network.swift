#if canImport(UIKit)
import ObjectiveC
import UIKit

/// Every URLSession request as an `http.request` event: route with ids replaced,
/// status, duration, size, GraphQL operation and errors behind HTTP 200, and a W3C
/// `traceparent` on first-party hosts so the request joins its backend trace.
///
/// The SDK only watches tasks (their resume and their state) and adds the header
/// when a request is created; it never takes over delivery, so an app's own session
/// delegate (certificate pinning, authentication) works as before.
final class NetworkTracker {
    final class Record {
        let wall = Date()
        let started = CACurrentMediaTime()
        var method = "GET"
        var route = "/"
        var host = ""
        var operation = GraphQL.Operation(name: "", type: "")
        var traceID = ""
        var firstParty = false
        var screen = ""
        var handlesCompletion = false
        var done = false
        var observation: NSKeyValueObservation?
    }

    static weak var shared: NetworkTracker?
    static var recordKey: UInt8 = 0
    static var traceKey: UInt8 = 0

    private let telemetry: Telemetry
    private let screens: ScreenTracker
    private let actions: ActionTracker
    private let hostsLock = NSLock()
    private var firstParty: [String]
    private let operationHeader: String
    let active: () -> Bool

    init(telemetry: Telemetry, screens: ScreenTracker, actions: ActionTracker, config: ArtemisConfig, active: @escaping () -> Bool) {
        self.telemetry = telemetry
        self.screens = screens
        self.actions = actions
        self.firstParty = config.firstPartyHosts.map { $0.lowercased() }
        self.operationHeader = config.graphQLOperationHeader
        self.active = active
    }

    func start() {
        NetworkTracker.shared = self
        NetworkHooks.install()
    }

    func setFirstPartyHosts(_ hosts: [String]) {
        hostsLock.lock(); defer { hostsLock.unlock() }
        firstParty = hosts.map { $0.lowercased() }
    }

    func isFirstParty(_ host: String) -> Bool {
        let h = host.lowercased()
        hostsLock.lock(); defer { hostsLock.unlock() }
        return firstParty.contains { h == $0 || h.hasSuffix("." + ($0.hasPrefix("*.") ? String($0.dropFirst(2)) : $0)) }
    }

    /// A new request on its way to a task: a first-party one gets `traceparent`.
    func prepare(_ request: URLRequest) -> (URLRequest, String) {
        guard active(), let url = request.url, let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
              request.value(forHTTPHeaderField: DiskQueue.skipHeader) == nil,
              isFirstParty(url.host ?? ""), request.value(forHTTPHeaderField: "traceparent") == nil else { return (request, "") }
        let trace = NetworkTracker.hex(16), span = NetworkTracker.hex(8)
        var r = request
        r.setValue("00-\(trace)-\(span)-01", forHTTPHeaderField: "traceparent")
        return (r, trace)
    }

    /// A task is resumed: its record starts, and its end is watched.
    func resumed(_ task: URLSessionTask) {
        guard active(), objc_getAssociatedObject(task, &NetworkTracker.recordKey) == nil,
              let req = task.originalRequest ?? task.currentRequest, let url = req.url,
              let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
              req.value(forHTTPHeaderField: DiskQueue.skipHeader) == nil else { return }
        let rec = Record()
        rec.method = req.httpMethod ?? "GET"
        rec.route = Redact.route(url.absoluteString)
        rec.host = url.host ?? ""
        rec.firstParty = isFirstParty(rec.host)
        rec.traceID = (objc_getAssociatedObject(task, &NetworkTracker.traceKey) as? String) ?? ""
        rec.handlesCompletion = (objc_getAssociatedObject(task, &NetworkHooks.wrappedKey) as? Bool) ?? false
        rec.screen = screens.currentName()
        let header = req.value(forHTTPHeaderField: operationHeader) ?? ""
        if !header.isEmpty || rec.route.hasSuffix("graphql") {
            let parsed = GraphQL.operation(body: req.httpBody)
            rec.operation = GraphQL.Operation(name: header.isEmpty ? parsed.name : Redact.cut(header, 128), type: parsed.type)
        }
        objc_setAssociatedObject(task, &NetworkTracker.recordKey, rec, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        screens.requestStarted()
        actions.requestStarted()
        if !rec.handlesCompletion {
            rec.observation = task.observe(\.state, options: [.new]) { [weak self] t, _ in
                if t.state == .completed { self?.finished(t, body: nil) }
            }
        }
    }

    /// The end of a request; `body` is there when the SDK saw the completion handler.
    func finished(_ task: URLSessionTask, body: Data?) {
        guard let rec = objc_getAssociatedObject(task, &NetworkTracker.recordKey) as? Record else { return }
        objc_sync_enter(rec)
        let already = rec.done
        rec.done = true
        objc_sync_exit(rec)
        if already { return }
        rec.observation?.invalidate()
        rec.observation = nil
        let ms = Int((CACurrentMediaTime() - rec.started) * 1000)
        var attrs: [String: Any?] = [
            "http.request.method": rec.method,
            "http.route": rec.route,
            "graphql.operation": rec.operation.name,
            "graphql.type": rec.operation.type,
            "screen.name": rec.screen,
            "http.first_party": rec.firstParty,
            "duration_ms": ms,
        ]
        var failed = false
        if let error = task.error as NSError? {
            if error.domain == NSURLErrorDomain && error.code == NSURLErrorCancelled { return }
            failed = true
            attrs["error.type"] = "\(error.domain)(\(error.code))"
            attrs["exception.message"] = Redact.text(error.localizedDescription, max: 256)
        } else if let http = task.response as? HTTPURLResponse {
            attrs["http.response.status_code"] = http.statusCode
            failed = http.statusCode >= 400
            if task.countOfBytesReceived > 0 { attrs["http.response.size"] = Int(task.countOfBytesReceived) }
            let json = (http.value(forHTTPHeaderField: "Content-Type") ?? "").contains("json")
            if json, !rec.operation.name.isEmpty || rec.route.hasSuffix("graphql"), let e = GraphQL.errors(body: body) {
                attrs["graphql.outcome"] = e.count > 0 ? "error" : "ok"
                if e.count > 0 {
                    failed = true
                    attrs["graphql.error_count"] = e.count
                    attrs["graphql.error_code"] = e.code
                    attrs["exception.message"] = e.message
                    attrs["graphql.partial"] = e.partial
                }
            }
        }
        if failed {
            screens.errorSeen()
            actions.errorSeen()
        }
        telemetry.event("http.request", attrs, time: rec.wall, traceID: rec.traceID)
    }

    static func hex(_ bytes: Int) -> String {
        var g = SystemRandomNumberGenerator()
        var out = ""
        repeat {
            out = (0..<bytes).map { _ in String(format: "%02x", UInt8.random(in: 0...255, using: &g)) }.joined()
        } while out.allSatisfy { $0 == "0" }
        return out
    }
}

/// The hooks: request-taking task factories (header, completion body) and `resume`
/// on every task class that has its own.
enum NetworkHooks {
    static var wrappedKey: UInt8 = 0
    private static var installed = false

    static func install() {
        guard !installed else { return }
        installed = true
        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }
        let sessionClass: AnyClass = object_getClass(session) ?? URLSession.self
        Swizzle.instance(sessionClass, NSSelectorFromString("dataTaskWithRequest:"), #selector(URLSession.artemis_dataTask(with:)))
        Swizzle.instance(sessionClass, NSSelectorFromString("dataTaskWithRequest:completionHandler:"), #selector(URLSession.artemis_dataTask(with:completionHandler:)))
        Swizzle.instance(sessionClass, NSSelectorFromString("uploadTaskWithRequest:fromData:"), #selector(URLSession.artemis_uploadTask(with:from:)))
        Swizzle.instance(sessionClass, NSSelectorFromString("uploadTaskWithRequest:fromData:completionHandler:"), #selector(URLSession.artemis_uploadTask(with:from:completionHandler:)))

        // NSURLSessionTask is a class cluster: hook `resume` on every class of a real
        // task that implements its own (the AFNetworking approach).
        guard let url = URL(string: "https://127.0.0.1/") else { return }
        let task = session.dataTask(with: url)
        defer { task.cancel() }
        let resume = #selector(URLSessionTask.resume)
        let ours = class_getInstanceMethod(URLSessionTask.self, #selector(URLSessionTask.artemis_resume))
        var cls: AnyClass? = object_getClass(task)
        while let c = cls, let m = class_getInstanceMethod(c, resume) {
            let superM = class_getSuperclass(c).flatMap { class_getInstanceMethod($0, resume) }
            if let ours = ours, superM == nil || method_getImplementation(m) != method_getImplementation(superM!) {
                if method_getImplementation(m) != method_getImplementation(ours) {
                    let original = method_getImplementation(m)
                    let block: @convention(block) (URLSessionTask) -> Void = { t in
                        NetworkTracker.shared?.resumed(t)
                        typealias Fn = @convention(c) (AnyObject, Selector) -> Void
                        unsafeBitCast(original, to: Fn.self)(t, resume)
                    }
                    method_setImplementation(m, imp_implementationWithBlock(block))
                }
            }
            cls = class_getSuperclass(c)
            if c == URLSessionTask.self { break }
        }
    }
}

extension URLSessionTask {
    /// Only a marker for the class walk; the hook itself is a block per class.
    @objc func artemis_resume() {}
}

extension URLSession {
    private func artemis_trace(_ task: URLSessionTask, _ trace: String, wrapped: Bool) {
        if !trace.isEmpty { objc_setAssociatedObject(task, &NetworkTracker.traceKey, trace, .OBJC_ASSOCIATION_RETAIN_NONATOMIC) }
        if wrapped { objc_setAssociatedObject(task, &NetworkHooks.wrappedKey, true, .OBJC_ASSOCIATION_RETAIN_NONATOMIC) }
    }

    @objc func artemis_dataTask(with request: URLRequest) -> URLSessionDataTask {
        let (r, trace) = NetworkTracker.shared?.prepare(request) ?? (request, "")
        let task = artemis_dataTask(with: r)
        artemis_trace(task, trace, wrapped: false)
        return task
    }

    @objc func artemis_dataTask(with request: URLRequest, completionHandler: @escaping (Data?, URLResponse?, Error?) -> Void) -> URLSessionDataTask {
        let (r, trace) = NetworkTracker.shared?.prepare(request) ?? (request, "")
        let box = TaskBox()
        let task = artemis_dataTask(with: r) { data, response, error in
            if let t = box.task { NetworkTracker.shared?.finished(t, body: data) }
            completionHandler(data, response, error)
        }
        box.task = task
        artemis_trace(task, trace, wrapped: true)
        return task
    }

    @objc func artemis_uploadTask(with request: URLRequest, from bodyData: Data) -> URLSessionUploadTask {
        let (r, trace) = NetworkTracker.shared?.prepare(request) ?? (request, "")
        let task = artemis_uploadTask(with: r, from: bodyData)
        artemis_trace(task, trace, wrapped: false)
        return task
    }

    @objc func artemis_uploadTask(with request: URLRequest, from bodyData: Data?, completionHandler: @escaping (Data?, URLResponse?, Error?) -> Void) -> URLSessionUploadTask {
        let (r, trace) = NetworkTracker.shared?.prepare(request) ?? (request, "")
        let box = TaskBox()
        let task = artemis_uploadTask(with: r, from: bodyData) { data, response, error in
            if let t = box.task { NetworkTracker.shared?.finished(t, body: data) }
            completionHandler(data, response, error)
        }
        box.task = task
        artemis_trace(task, trace, wrapped: true)
        return task
    }
}

private final class TaskBox {
    weak var task: URLSessionTask?
}
#endif
