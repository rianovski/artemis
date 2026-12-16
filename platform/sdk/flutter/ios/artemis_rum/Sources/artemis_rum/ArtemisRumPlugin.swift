@preconcurrency import Flutter
import Foundation

public final class ArtemisRumPlugin: NSObject, FlutterPlugin {
    private let connection = FlutterHost.connection()
    public static func register(with registrar: FlutterPluginRegistrar) {
        registrar.addMethodCallDelegate(ArtemisRumPlugin(), channel: FlutterMethodChannel(name: "io.artemis/rum", binaryMessenger: registrar.messenger()))
    }
    public func detachFromEngine(for registrar: FlutterPluginRegistrar) { connection?.invalidate() }
    public func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
        guard let connection else { result(FlutterError(code: "E_ARTEMIS", message: "Native host not installed", details: nil)); return }
        let reply: (String?) -> Void = { value in
            if let value { result(value) } else { result(FlutterError(code: "E_ARTEMIS", message: "Native operation rejected", details: nil)) }
        }
        switch call.method {
        case "state": reply(connection.state())
        case "consent":
            guard let value = call.arguments as? Bool else { reply(nil); return }
            connection.consent(value, completion: reply)
        case "resetAccount": connection.resetAccount(reply)
        case "networkPrepare":
            guard let args = call.arguments as? [String: Any], let lease = args["lease"] as? String, let origin = args["origin"] as? String, let route = args["route"] as? String else { reply(nil); return }
            connection.networkPrepare(lease, origin: origin, route: route, completion: reply)
        case "networkComplete":
            guard let args = call.arguments as? [String: Any], let lease = args["lease"] as? String, let handle = args["handle"] as? String else { result(false); return }
            connection.networkComplete(lease, handle: handle, status: args["status"] as? NSNumber) { result($0) }
        case "capture":
            guard let args = call.arguments as? [String: Any], let lease = args["lease"] as? String,
                  let kind = args["kind"] as? String, let label = args["label"] as? String,
                  let keys = args["keys"] as? [String], let values = args["values"] as? [NSNumber], keys.count <= 32 else { result(false); return }
            connection.capture(lease, kind: kind, label: label, keys: keys, values: values) { result($0) }
        case "flush": connection.flush { result($0) }
        case "stats": connection.stats(reply)
        default: result(FlutterMethodNotImplemented)
        }
    }
}
