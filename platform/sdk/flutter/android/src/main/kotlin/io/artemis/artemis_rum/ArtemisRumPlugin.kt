package io.artemis.artemis_rum

import android.os.Handler
import android.os.Looper
import io.flutter.embedding.engine.plugins.FlutterPlugin
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel

class ArtemisRumPlugin : FlutterPlugin, MethodChannel.MethodCallHandler {
    private lateinit var channel: MethodChannel
    private var connection: ArtemisFlutter.Connection? = null
    private val main = Handler(Looper.getMainLooper())
    override fun onAttachedToEngine(binding: FlutterPlugin.FlutterPluginBinding) {
        connection = ArtemisFlutter.connect()
        channel = MethodChannel(binding.binaryMessenger, "io.artemis/rum")
        channel.setMethodCallHandler(this)
    }
    override fun onDetachedFromEngine(binding: FlutterPlugin.FlutterPluginBinding) {
        connection?.invalidate(); connection = null; channel.setMethodCallHandler(null)
    }
    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        try {
            val owner = requireNotNull(connection)
            when (call.method) {
                "state" -> result.success(owner.state())
                "consent" -> owner.consent(call.arguments as Boolean).whenComplete { value, error -> main.post { if (error == null) result.success(value) else result.error("E_ARTEMIS", "Native operation rejected", null) } }
                "resetAccount" -> owner.reset().whenComplete { value, error -> main.post { if (error == null) result.success(value) else result.error("E_ARTEMIS", "Native operation rejected", null) } }
                "networkPrepare" -> {
                    val args = call.arguments as Map<*, *>
                    result.success(owner.networkPrepare(args["lease"] as String, args["origin"] as String, args["route"] as String))
                }
                "networkComplete" -> {
                    val args = call.arguments as Map<*, *>
                    val status = args["status"] as? Int
                    if (args["status"] != null && status == null) { result.success(false); return }
                    result.success(owner.networkComplete(args["lease"] as String, args["handle"] as String, status))
                }
                "capture" -> {
                    val args = call.arguments as Map<*, *>
                    val keys = args["keys"] as List<*>
                    val values = args["values"] as List<*>
                    if (keys.size > 32 || keys.size != values.size) { result.success(false); return }
                    result.success(owner.capture(args["lease"] as String, args["kind"] as String, args["label"] as String, keys.map { it as String }, values.map { (it as Number).toDouble() }))
                }
                "flush" -> owner.flush().whenComplete { value, error -> main.post { if (error == null) result.success(value) else result.error("E_ARTEMIS", "Native operation rejected", null) } }
                "stats" -> result.success(owner.stats())
                else -> result.notImplemented()
            }
        } catch (_: Exception) { result.error("E_ARTEMIS", "Native operation rejected", null) }
    }
}
