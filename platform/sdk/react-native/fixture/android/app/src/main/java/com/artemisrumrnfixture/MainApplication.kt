package com.artemisrumrnfixture

import android.app.Application
import io.artemis.rum.*
import io.artemis.rum.reactnative.ArtemisReactNative
import io.artemis.rum.reactnative.ReactNativeNetworkInterceptor
import com.facebook.react.modules.network.OkHttpClientProvider
import java.net.URI
import java.net.URL
import java.security.KeyStore
import java.security.cert.CertificateFactory
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManagerFactory
import org.json.JSONObject
import com.facebook.react.PackageList
import com.facebook.react.ReactApplication
import com.facebook.react.ReactHost
import com.facebook.react.ReactNativeApplicationEntryPoint.loadReactNative
import com.facebook.react.defaults.DefaultReactHost.getDefaultReactHost

class MainApplication : Application(), ReactApplication {

  override val reactHost: ReactHost by lazy {
    getDefaultReactHost(
      context = applicationContext,
      packageList =
        PackageList(this).packages.apply {
          // Packages that cannot be autolinked yet can be added manually here, for example:
          // add(MyReactNativePackage())
        },
    )
  }

  lateinit var rum: ArtemisRum
    private set
  var collectorBackend: String? = null
    private set
  override fun onCreate() {
    super.onCreate()
    val offline = RumTransport { object : RumCall {
      override fun execute(): WireResponse = throw java.io.IOException("Internal fixture offline")
      override fun cancel() = Unit
    } }
    val labels = setOf("Home", "Details", "tap", "handled_error", "unhandled_exception", "unhandled_rejection", "timing", "/orders/{id}", "native_action")
    val metrics = setOf("network.duration_ms", "network.status", "ui.frame_duration_ms", "ui.frame_interval_max_ms", "js.event_loop_delay_ms", "js.frame_interval_max_ms")
    val configuration = java.io.File(getExternalFilesDir(null), "collector.json").takeIf { it.isFile }?.readText()?.let(::JSONObject)
    val endpoint = configuration?.getString("endpoint") ?: "https://collector.invalid"
    val publicKey = configuration?.getString("public_key") ?: "p".repeat(32)
    val backend = configuration?.getString("backend")
    collectorBackend = backend
    val transport = configuration?.let { config ->
      val certificate = CertificateFactory.getInstance("X.509").generateCertificate(config.getString("ca").byteInputStream())
      val store = KeyStore.getInstance(KeyStore.getDefaultType()).apply { load(null); setCertificateEntry("fixture", certificate) }
      val managers = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).apply { init(store) }
      val context = SSLContext.getInstance("TLS").apply { init(null, managers.trustManagers, null) }
      OkHttpClientProvider.setOkHttpClientFactory {
        OkHttpClientProvider.createClientBuilder(this)
          .sslSocketFactory(context.socketFactory, managers.trustManagers.single() as javax.net.ssl.X509TrustManager)
          .addNetworkInterceptor(ReactNativeNetworkInterceptor(rum, labels))
          .addNetworkInterceptor { chain ->
            android.util.Log.i("ArtemisRNCollector", "ARTEMIS_RN_FETCH_WIRE trace=${chain.request().header("traceparent") != null} route=${chain.request().header("X-Artemis-RUM-Route") != null} lease=${chain.request().header("X-Artemis-RUM-Lease") != null}")
            chain.proceed(chain.request())
          }.build()
      }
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
          request.headers["X-Artemis-Session-Id"]?.let { android.util.Log.i("ArtemisRNCollector", "ARTEMIS_RN_COLLECTOR_SESSION $it") }
          val call = connection(request.uri.toString()); active = call
          try {
            call.requestMethod = "POST"; call.doOutput = true
            call.setRequestProperty("Content-Type", "application/json")
            request.headers.forEach { (key, value) -> call.setRequestProperty(key, value) }
            call.outputStream.use { it.write(request.body()) }
            val code = call.responseCode
            android.util.Log.i("ArtemisRNCollector", "ARTEMIS_RN_COLLECTOR_STATUS $code")
            val source = if (code < 400) call.inputStream else call.errorStream
            val bytes = source?.use { it.readNBytes(8193) } ?: byteArrayOf()
            require(bytes.size <= 8192)
            if (code == 200 && request.uri.path.endsWith("/events")) {
              val previous = ambiguousBatch
              if (previous == null) {
                ambiguousBatch = request.body()
                throw java.io.IOException("Fixture ambiguous committed response")
              }
              require(previous.contentEquals(request.body()))
              android.util.Log.i("ArtemisRNCollector", "ARTEMIS_RN_COLLECTOR_RETRY_VERIFIED")
            }
            return WireResponse(code, bytes.toString(Charsets.UTF_8), call.getHeaderField("Retry-After"))
          } finally { call.disconnect(); active = null }
        }
      } }
    } ?: offline
    rum = ArtemisRum(RumConfig(URI(endpoint), publicKey, "react-native-fixture", "1", "rn-0881", labels, metrics, traceHosts = backend?.let { setOf(URI(it).host) } ?: emptySet(), platform = "react_native"), transport)
    ArtemisReactNative.install(rum, ArtemisReactNative.Policy(labels, metrics, nativeNetwork = configuration != null))
    loadReactNative(this)
  }
}
