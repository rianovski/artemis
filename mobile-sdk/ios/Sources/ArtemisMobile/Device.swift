#if canImport(UIKit)
import CoreLocation
import os
import Network
import UIKit

/// What a device is, sent once per process on the resource: model, screen, phone or
/// tablet, CPU and where the app came from. Nothing here changes while the app runs.
enum DeviceInfo {
    static func resource() -> [String: String] {
        var out: [String: String] = [:]
        let screen = UIScreen.main
        let px = screen.nativeBounds.size
        // Portrait order, so one phone is one resolution whichever way it was held.
        out["screen.resolution"] = "\(Int(min(px.width, px.height)))x\(Int(max(px.width, px.height)))"
        out["screen.density_bucket"] = "@\(Int(screen.nativeScale.rounded()))x"
        out["screen.density_dpi"] = String(Int(screen.nativeScale.rounded()) * 160)
        out["device.type"] = UIDevice.current.userInterfaceIdiom == .pad ? "tablet" : "phone"
        out["device.cpu_abi"] = cpu()
        out["app.install_source"] = installSource()
        return out
    }

    /// `iPhone15,2`; the simulator reports the model it simulates.
    static func model() -> String {
        if let sim = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] { return sim }
        var info = utsname()
        uname(&info)
        return withUnsafeBytes(of: &info.machine) { raw in
            String(decoding: raw.prefix { $0 != 0 }, as: UTF8.self)
        }
    }

    static func cpu() -> String {
        #if arch(arm64)
        return "arm64"
        #elseif arch(x86_64)
        return "x86_64"
        #else
        return "unknown"
        #endif
    }

    /// App Store, TestFlight, or a development/enterprise build.
    static func installSource() -> String {
        #if targetEnvironment(simulator)
        return "simulator"
        #else
        if Bundle.main.path(forResource: "embedded", ofType: "mobileprovision") != nil { return "development" }
        if Bundle.main.appStoreReceiptURL?.lastPathComponent == "sandboxReceipt" { return "testflight" }
        return "app_store"
        #endif
    }
}

/// Where and how the device is used, on every event as globals: language, time zone,
/// orientation, network, country and, when the app already holds location permission,
/// the city. The SDK never asks for a permission and never sends a coordinate.
final class Surroundings {
    private let telemetry: Telemetry
    private let collectLocation: Bool
    private var lastLocated: Date?
    private var locating = false
    private let monitor = NWPathMonitor()
    private var networkType = ""
    private var offlineSince: Date?

    init(telemetry: Telemetry, collectLocation: Bool) {
        self.telemetry = telemetry
        self.collectLocation = collectLocation
    }

    func start() {
        refresh()
        let nc = NotificationCenter.default
        nc.addObserver(forName: UIDevice.orientationDidChangeNotification, object: nil, queue: .main) { [weak self] _ in self?.refresh() }
        nc.addObserver(forName: NSLocale.currentLocaleDidChangeNotification, object: nil, queue: .main) { [weak self] _ in self?.refresh() }
        nc.addObserver(forName: .NSSystemTimeZoneDidChange, object: nil, queue: .main) { [weak self] _ in self?.refresh() }
        monitor.pathUpdateHandler = { [weak self] path in self?.network(path) }
        monitor.start(queue: DispatchQueue(label: "artemis.network"))
    }

    func refresh() {
        let locale = Locale.current
        telemetry.setGlobal("device.locale", locale.identifier.replacingOccurrences(of: "_", with: "-"))
        let tz = TimeZone.current
        telemetry.setGlobal("device.timezone", tz.identifier)
        telemetry.setGlobal("device.timezone_offset_min", String(tz.secondsFromGMT() / 60))
        DispatchQueue.main.async { [weak self] in
            let landscape = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first?.interfaceOrientation.isLandscape ?? false
            self?.telemetry.setGlobal("screen.orientation", landscape ? "landscape" : "portrait")
        }
        // iOS hands apps no carrier country any more: the region setting is the country.
        if telemetry.global("geo.country.source") != "location", let region = locale.regionCode, region.count == 2 {
            telemetry.setGlobal("geo.country.iso_code", region.uppercased())
            telemetry.setGlobal("geo.country.source", "locale")
        }
        if collectLocation { locateCity() }
    }

    private func network(_ path: NWPath) {
        let now: String
        if path.status != .satisfied { now = "none" }
        else if path.usesInterfaceType(.wifi) { now = "wifi" }
        else if path.usesInterfaceType(.cellular) { now = "cellular" }
        else if path.usesInterfaceType(.wiredEthernet) { now = "ethernet" }
        else { now = "other" }
        let before = networkType
        guard now != before else { return }
        networkType = now
        telemetry.setGlobal("network.type", now)
        if before.isEmpty { return }
        var offlineMs: Int?
        if now == "none" { offlineSince = Date() } else if let since = offlineSince {
            offlineMs = Int(Date().timeIntervalSince(since) * 1000)
            offlineSince = nil
        }
        telemetry.event("network.change", [
            "network.type": now,
            "network.previous": before,
            "network.online": now != "none",
            "offline_ms": offlineMs,
        ])
    }

    private func authorized() -> Bool {
        let status: CLAuthorizationStatus
        if #available(iOS 14.0, *) { status = CLLocationManager().authorizationStatus } else { status = CLLocationManager.authorizationStatus() }
        return status == .authorizedWhenInUse || status == .authorizedAlways
    }

    /// The last fix the system already holds (at most a day old, every 30 minutes),
    /// turned into a city on the device; the coordinate is dropped.
    private func locateCity() {
        if let last = lastLocated, Date().timeIntervalSince(last) < 30 * 60 { return }
        guard !locating, authorized(), let fix = CLLocationManager().location,
              Date().timeIntervalSince(fix.timestamp) < 24 * 3600 else { return }
        locating = true
        CLGeocoder().reverseGeocodeLocation(fix, preferredLocale: Locale(identifier: "en_US")) { [weak self] places, _ in
            guard let self = self else { return }
            self.locating = false
            guard let p = places?.first else { return }
            if let city = p.locality ?? p.subAdministrativeArea, !city.isEmpty { self.telemetry.setGlobal("geo.locality.name", Redact.cut(city, 64)) }
            if let region = p.administrativeArea, !region.isEmpty { self.telemetry.setGlobal("geo.region.name", Redact.cut(region, 64)) }
            if let cc = p.isoCountryCode, cc.count == 2 {
                self.telemetry.setGlobal("geo.country.iso_code", cc.uppercased())
                self.telemetry.setGlobal("geo.country.source", "location")
            }
            self.lastLocated = Date()
        }
    }
}

/// Battery, heat, power saving, storage and memory every 5 minutes, and memory warnings.
final class DeviceVitals {
    private let telemetry: Telemetry
    private var timer: Timer?

    init(telemetry: Telemetry) { self.telemetry = telemetry }

    func start() {
        UIDevice.current.isBatteryMonitoringEnabled = true
        NotificationCenter.default.addObserver(forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main) { [weak self] _ in
            self?.telemetry.event("app.memory_warning", ["memory.trim_level": "low_memory", "memory.app_mb": DeviceVitals.footprintMB()])
        }
        timer = Timer.scheduledTimer(withTimeInterval: 300, repeats: true) { [weak self] _ in self?.report() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 10) { [weak self] in self?.report() }
    }

    private func report() {
        var attrs: [String: Any?] = [:]
        let d = UIDevice.current
        if d.batteryLevel >= 0 { attrs["battery.level"] = Int(d.batteryLevel * 100) }
        attrs["battery.charging"] = d.batteryState == .charging || d.batteryState == .full
        let thermal: [ProcessInfo.ThermalState: String] = [.nominal: "none", .fair: "light", .serious: "severe", .critical: "critical"]
        attrs["thermal.status"] = thermal[ProcessInfo.processInfo.thermalState] ?? "unknown"
        attrs["power.save"] = ProcessInfo.processInfo.isLowPowerModeEnabled
        if let fs = try? URL(fileURLWithPath: NSHomeDirectory()).resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey, .volumeTotalCapacityKey]) {
            if let free = fs.volumeAvailableCapacityForImportantUsage { attrs["storage.free_mb"] = Int(free / (1024 * 1024)) }
            if let total = fs.volumeTotalCapacity { attrs["storage.total_mb"] = total / (1024 * 1024) }
        }
        attrs["memory.total_mb"] = Int(ProcessInfo.processInfo.physicalMemory / (1024 * 1024))
        attrs["memory.app_mb"] = DeviceVitals.footprintMB()
        if #available(iOS 13.0, *) { attrs["memory.available_mb"] = Int(os_proc_available_memory() / (1024 * 1024)) }
        telemetry.event("device.vitals", attrs)
    }

    /// The app's physical footprint, the figure iOS kills apps by.
    static func footprintMB() -> Int? {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
        let kr = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count) }
        }
        return kr == KERN_SUCCESS ? Int(info.phys_footprint / (1024 * 1024)) : nil
    }
}
#endif
