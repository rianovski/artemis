import Foundation

/// Everything is written to disk first and sent from there, so a device that loses
/// its network keeps its data and sends it when it is back (up to 18 hours; the
/// intake refuses older data). Oldest files go first when a channel passes its cap.
final class DiskQueue {
    enum Channel: String, CaseIterable {
        case logs, replay

        var path: String { self == .logs ? "/v1/logs" : "/v1/replay" }
        var maxBytes: Int { self == .logs ? 8 << 20 : 24 << 20 }
    }

    private let root: URL
    /// Intake addresses in the order to try them (remote config first, the built one last).
    private let endpoints: () -> [String]
    private let appKey: String
    private let maxAge: TimeInterval = 18 * 3600
    private let fm = FileManager.default
    private let work = DispatchQueue(label: "artemis.upload", qos: .utility)
    private let lock = NSLock()
    private var seq: UInt64 = 0
    private var sending = false
    private var backoff: TimeInterval = 0
    private let session: URLSession
    var enabled = true
    /// When above zero, data waits this long and goes in one batch instead of at once.
    var interval: TimeInterval = 0

    init(root: URL, endpoints: @escaping () -> [String], appKey: String) {
        self.root = root
        self.endpoints = endpoints
        self.appKey = appKey
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 30
        cfg.waitsForConnectivity = false
        // The SDK's own uploads are never measured: no protocol of ours is in here.
        cfg.protocolClasses = []
        session = URLSession(configuration: cfg)
        for c in Channel.allCases {
            try? fm.createDirectory(at: dir(c), withIntermediateDirectories: true)
        }
    }

    private func dir(_ c: Channel) -> URL { root.appendingPathComponent(c.rawValue, isDirectory: true) }

    /// Stores one request body (gzipped here) for a channel.
    func put(_ channel: Channel, _ body: Data) {
        guard enabled, !body.isEmpty, let gz = Gzip.compress(body) else { return }
        lock.lock()
        seq += 1
        let name = String(format: "%013llu-%06llu.gz", UInt64(Date().timeIntervalSince1970 * 1000), seq % 1_000_000)
        lock.unlock()
        let tmp = dir(channel).appendingPathComponent(name + ".tmp")
        do {
            try gz.write(to: tmp, options: .atomic)
            try fm.moveItem(at: tmp, to: dir(channel).appendingPathComponent(name))
        } catch {
            // Monitoring never breaks the app: a full disk only loses telemetry.
            return
        }
        trim(channel)
        if interval > 0 { scheduleBatch() } else { kick() }
    }

    private var batchPending = false

    private func scheduleBatch() {
        work.async { [weak self] in
            guard let self = self, !self.batchPending else { return }
            self.batchPending = true
            self.work.asyncAfter(deadline: .now() + self.interval) { [weak self] in
                self?.batchPending = false
                self?.kick()
            }
        }
    }

    func clear() {
        for c in Channel.allCases { for f in files(c) { try? fm.removeItem(at: f) } }
    }

    private func files(_ c: Channel) -> [URL] {
        let list = (try? fm.contentsOfDirectory(at: dir(c), includingPropertiesForKeys: [.fileSizeKey])) ?? []
        return list.filter { $0.pathExtension == "gz" }.sorted { $0.lastPathComponent < $1.lastPathComponent }
    }

    private func size(_ f: URL) -> Int { (try? f.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0 }

    private func trim(_ c: Channel) {
        let list = files(c)
        var total = list.reduce(0) { $0 + size($1) }
        for f in list where total > c.maxBytes {
            total -= size(f)
            try? fm.removeItem(at: f)
        }
    }

    /// Sends what is waiting, one file at a time, until the queue is empty or a send fails.
    func kick() {
        work.async { [weak self] in
            guard let self = self, !self.sending else { return }
            self.sending = true
            self.sendNext(0)
        }
    }

    private func next() -> (DiskQueue.Channel, URL)? {
        let now = Date().timeIntervalSince1970 * 1000
        for c in Channel.allCases {
            for f in files(c) {
                let written = Double(f.lastPathComponent.split(separator: "-").first ?? "") ?? 0
                if now - written > maxAge * 1000 {
                    try? fm.removeItem(at: f)
                    continue
                }
                return (c, f)
            }
        }
        return nil
    }

    /// Sends the oldest file to address [index]; one that cannot be reached passes to the next.
    private func sendNext(_ index: Int = 0) {
        let list = endpoints()
        guard enabled, let (channel, file) = next(), let gz = try? Data(contentsOf: file),
              index < list.count, let url = URL(string: list[index] + channel.path) else {
            sending = false
            return
        }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.setValue("gzip", forHTTPHeaderField: "Content-Encoding")
        req.setValue(appKey, forHTTPHeaderField: "X-Artemis-App-Key")
        req.setValue("artemis-mobile-ios/\(Telemetry.sdkVersion)", forHTTPHeaderField: "User-Agent")
        req.setValue(DiskQueue.skipHeaderValue, forHTTPHeaderField: DiskQueue.skipHeader)
        session.uploadTask(with: req, from: gz) { [weak self] _, response, _ in
            guard let self = self else { return }
            self.work.async {
                let code = (response as? HTTPURLResponse)?.statusCode ?? 0
                if code == 0 && index + 1 < list.count {
                    self.sendNext(index + 1)
                    return
                }
                if (200..<300).contains(code) || ((400..<500).contains(code) && code != 408 && code != 429) {
                    // Sent, or refused for good (bad key, bad body, too large): retrying cannot help.
                    try? self.fm.removeItem(at: file)
                    self.backoff = 0
                    self.sendNext()
                } else {
                    self.backoff = self.backoff == 0 ? 5 : min(self.backoff * 2, 300)
                    self.sending = false
                    self.work.asyncAfter(deadline: .now() + self.backoff) { [weak self] in self?.kick() }
                }
            }
        }.resume()
    }

    /// Marks the SDK's own requests so the URLSession instrumentation leaves them alone.
    static let skipHeader = "X-Artemis-Internal"
    static let skipHeaderValue = "1"
}

/// gzip (RFC 1952) around Apple's raw DEFLATE, so nothing outside the system is needed.
enum Gzip {
    static func compress(_ data: Data) -> Data? {
        guard let deflated = try? (data as NSData).compressed(using: .zlib) as Data else { return nil }
        var out = Data([0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff])
        out.append(deflated)
        var crc = crc32(data).littleEndian
        var size = UInt32(truncatingIfNeeded: data.count).littleEndian
        withUnsafeBytes(of: &crc) { out.append(contentsOf: $0) }
        withUnsafeBytes(of: &size) { out.append(contentsOf: $0) }
        return out
    }

    private static let table: [UInt32] = (0..<256).map { i -> UInt32 in
        var c = UInt32(i)
        for _ in 0..<8 { c = (c & 1) != 0 ? 0xEDB88320 ^ (c >> 1) : c >> 1 }
        return c
    }

    static func crc32(_ data: Data) -> UInt32 {
        var c: UInt32 = 0xffff_ffff
        for b in data { c = table[Int((c ^ UInt32(b)) & 0xff)] ^ (c >> 8) }
        return c ^ 0xffff_ffff
    }
}
