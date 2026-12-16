package io.artemis.artemis_rum_example
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.artemis.artemis_rum.ArtemisFlutter
import io.artemis.rum.*
import java.net.URI
import java.net.URL
import java.security.KeyStore
import java.security.cert.CertificateFactory
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManagerFactory
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean

import io.flutter.plugin.common.MethodChannel
class MainActivity : FlutterActivity() {
    companion object { var rum: ArtemisRum? = null }
    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        val configurationFile = java.io.File(getExternalFilesDir(null), "collector.json")
        val fixtureConfig = configurationFile.takeIf { it.isFile }?.readText()?.let(::JSONObject)
        if (rum == null) {
            val labels = setOf("Home", "tap", "framework_error", "async_error", "isolate_error", "timing", "/orders/{id}", "native_action")
            val metrics = setOf("network.duration_ms", "network.status", "flutter.build_ms", "flutter.raster_ms")
            val offline = RumTransport { object : RumCall {
                override fun execute(): WireResponse = throw java.io.IOException("Offline fixture")
                override fun cancel() = Unit
            } }
    val configuration = fixtureConfig
    val endpoint = configuration?.getString("endpoint") ?: "https://collector.invalid"
    val publicKey = configuration?.getString("public_key") ?: "p".repeat(32)
    val backend = configuration?.getString("backend")
    val transport = configuration?.let { config ->
      val certificate = CertificateFactory.getInstance("X.509").generateCertificate(config.getString("ca").byteInputStream())
      val store = KeyStore.getInstance(KeyStore.getDefaultType()).apply { load(null); setCertificateEntry("fixture", certificate) }
      val managers = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).apply { init(store) }
      val context = SSLContext.getInstance("TLS").apply { init(null, managers.trustManagers, null) }
      val once = AtomicBoolean(false)
      var ambiguousBatch: ByteArray? = null
      fun connection(url: String): HttpsURLConnection {
        require(URI(url).scheme == "https")
        return (URL(url).openConnection() as HttpsURLConnection).apply {
          sslSocketFactory = context.socketFactory; instanceFollowRedirects = false; connectTimeout = 5000; readTimeout = 5000
        }
      }
      RumTransport { request -> object : RumCall {
        @Volatile var active: HttpsURLConnection? = null
        override fun cancel() { active?.disconnect() }
        override fun execute(): WireResponse {
          request.headers["X-Artemis-Session-Id"]?.let { android.util.Log.i("ArtemisFlutterCollector", "ARTEMIS_FLUTTER_COLLECTOR_SESSION $it") }
          if (backend != null && config.optString("dart_network").isEmpty() && once.compareAndSet(false, true)) {
            val lease = requireNotNull(requireNotNull(rum).captureLease())
            val uri = URI(backend)
            val trace = requireNotNull(requireNotNull(rum).traceContext(lease, uri.scheme, uri.host))
            val call = connection(backend); active = call
            val start = android.os.SystemClock.elapsedRealtime()
            try {
              call.setRequestProperty("traceparent", trace.traceparent())
              val code = call.responseCode
              require(code == 200)
              require(requireNotNull(rum).network(lease, "/orders/{id}", android.os.SystemClock.elapsedRealtime() - start, code, trace))
            } finally { call.disconnect(); active = null }
          }
          val call = connection(request.uri.toString()); active = call
          try {
            call.requestMethod = "POST"; call.doOutput = true
            call.setRequestProperty("Content-Type", "application/json")
            request.headers.forEach { (key, value) -> call.setRequestProperty(key, value) }
            call.outputStream.use { it.write(request.body()) }
            val code = call.responseCode
            android.util.Log.i("ArtemisFlutterCollector", "ARTEMIS_FLUTTER_COLLECTOR_STATUS $code")
            val source = if (code < 400) call.inputStream else call.errorStream
            val bytes = source?.use { it.readNBytes(8193) } ?: byteArrayOf()
            require(bytes.size <= 8192)
            if (code == 200 && request.uri.path.endsWith("/events")) {
              val previous = ambiguousBatch
              if (previous == null) { ambiguousBatch = request.body(); throw java.io.IOException("Fixture committed response loss") }
              require(previous.contentEquals(request.body()))
              android.util.Log.i("ArtemisFlutterCollector", "ARTEMIS_FLUTTER_COLLECTOR_RETRY_VERIFIED")
            }
            return WireResponse(code, bytes.toString(Charsets.UTF_8), call.getHeaderField("Retry-After"))
          } finally { call.disconnect(); active = null }
        }
      } }
    } ?: offline

            val client = ArtemisRum(RumConfig(URI(endpoint), publicKey, "flutter-fixture", "1", "flutter-3501", labels, metrics, traceHosts = backend?.let { setOf(URI(it).host) } ?: emptySet(), platform = "flutter"), transport)
            rum = client
            val origins = backend?.let { target -> val uri = URI(target); setOf("https://" + uri.host.lowercase() + (if (uri.port == -1 || uri.port == 443) "" else ":" + uri.port)) } ?: emptySet()
            ArtemisFlutter.install(client, ArtemisFlutter.Policy(labels, metrics, traceOrigins = origins))
        }
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "io.artemis/fixture").setMethodCallHandler { call, result ->
            when (call.method) {
                "networkConfiguration" -> result.success(if (fixtureConfig != null && fixtureConfig.optString("dart_network").isNotEmpty()) mapOf("backend" to fixtureConfig.getString("backend"), "ca" to fixtureConfig.getString("ca"), "mode" to fixtureConfig.getString("dart_network")) else null)
                "nativeAction" -> result.success(rum?.action("native_action") ?: false)
                "report" -> {
                    val checks = call.arguments as? Map<*, *>
                    if (checks != null && checks.size <= 32 && checks.keys.all { it is String && it.length <= 32 } && checks.values.all { it is Boolean }) {
                        android.util.Log.i("ArtemisFixture", "ARTEMIS_FLUTTER_FIXTURE " + org.json.JSONObject(checks).toString()); result.success(true)
                    } else result.success(false)
                }
                else -> result.notImplemented()
            }
        }
    }
}
