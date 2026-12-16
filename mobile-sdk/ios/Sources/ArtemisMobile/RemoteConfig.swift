import Foundation

/// What an administrator set for this app in Artemis Insight (Manage Observability ›
/// Keys & settings), read from the intake's `/v1/config`. An absent field keeps what
/// the app was built with; anything malformed counts as absent.
struct Remote: Equatable {
    var disabled = false
    var sessionSampleRate: Double?
    var replaySampleRate: Double?
    /// Mask every replay text. Only ever makes the replay stricter.
    var maskAllText = false
    var batchIntervalSeconds: Int?
    var firstPartyHosts: [String]?
    /// Intake addresses tried before the built-in one.
    var endpoints: [String] = []

    private static let host = try! NSRegularExpression(pattern: "^(\\*\\.)?[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$")
    private static let endpoint = try! NSRegularExpression(pattern: "^https://[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]{0,200})?$")

    private static func matches(_ re: NSRegularExpression, _ s: String) -> Bool {
        re.firstMatch(in: s, range: NSRange(s.startIndex..., in: s)) != nil
    }

    static func parse(_ data: Data) -> Remote {
        guard let o = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return Remote() }
        func rate(_ k: String) -> Double? {
            guard let n = o[k] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else { return nil }
            let d = n.doubleValue
            return (0...1).contains(d) ? d : nil
        }
        func list(_ k: String, _ re: NSRegularExpression, _ max: Int) -> [String]? {
            guard let a = o[k] as? [Any] else { return nil }
            return a.prefix(max).compactMap { ($0 as? String)?.trimmingCharacters(in: .whitespaces) }.filter { matches(re, $0) }
        }
        var r = Remote()
        r.disabled = o["disabled"] as? Bool ?? false
        r.sessionSampleRate = rate("session_sample_rate")
        r.replaySampleRate = rate("replay_sample_rate")
        r.maskAllText = o["mask_all_text"] as? Bool ?? false
        if let n = o["batch_interval_seconds"] as? Int, (5...300).contains(n) { r.batchIntervalSeconds = n }
        if let hosts = list("first_party_hosts", host, 20), !hosts.isEmpty { r.firstPartyHosts = hosts }
        r.endpoints = (list("endpoints", endpoint, 4) ?? []).map { $0.hasSuffix("/") ? String($0.dropLast()) : $0 }
        return r
    }
}

/// Keeps `Remote` fresh: applies the copy on disk at start (so a kill switch holds
/// before the network is up), then asks the intake every 15 minutes with the last
/// ETag. A failed read keeps what it has.
final class RemoteConfig {
    private let dir: URL
    private let endpoints: () -> [String]
    private let appKey: String
    private let apply: (Remote) -> Void
    private let period: TimeInterval
    private let work = DispatchQueue(label: "artemis.config", qos: .utility)
    private let session: URLSession
    private var body: URL { dir.appendingPathComponent("config.json") }
    private var tag: URL { dir.appendingPathComponent("config.etag") }

    init(dir: URL, endpoints: @escaping () -> [String], appKey: String, period: TimeInterval = 15 * 60, apply: @escaping (Remote) -> Void) {
        self.dir = dir
        self.endpoints = endpoints
        self.appKey = appKey
        self.period = period
        self.apply = apply
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 15
        cfg.protocolClasses = []
        session = URLSession(configuration: cfg)
    }

    func start() {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        if let data = try? Data(contentsOf: body) { apply(Remote.parse(data)) }
        work.async { [weak self] in self?.fetch(0) }
    }

    private func schedule() {
        work.asyncAfter(deadline: .now() + period) { [weak self] in self?.fetch(0) }
    }

    private func fetch(_ index: Int) {
        let list = endpoints()
        guard index < list.count, let url = URL(string: list[index] + "/v1/config") else { schedule(); return }
        var req = URLRequest(url: url)
        req.setValue(appKey, forHTTPHeaderField: "X-Artemis-App-Key")
        req.setValue("artemis-mobile-ios/\(Telemetry.sdkVersion)", forHTTPHeaderField: "User-Agent")
        req.setValue(DiskQueue.skipHeaderValue, forHTTPHeaderField: DiskQueue.skipHeader)
        if FileManager.default.fileExists(atPath: body.path), let etag = try? String(contentsOf: tag, encoding: .utf8) {
            req.setValue(etag.trimmingCharacters(in: .whitespacesAndNewlines), forHTTPHeaderField: "If-None-Match")
        }
        session.dataTask(with: req) { [weak self] data, response, _ in
            guard let self = self else { return }
            self.work.async {
                guard let http = response as? HTTPURLResponse else { self.fetch(index + 1); return }
                if http.statusCode == 200, let data = data {
                    try? data.write(to: self.body, options: .atomic)
                    if let etag = http.value(forHTTPHeaderField: "ETag") {
                        try? etag.write(to: self.tag, atomically: true, encoding: .utf8)
                    } else {
                        try? FileManager.default.removeItem(at: self.tag)
                    }
                    self.apply(Remote.parse(data))
                }
                // 304 keeps the copy; any other answer would be the same from another address.
                self.schedule()
            }
        }.resume()
    }
}
