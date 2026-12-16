package io.artemis.rum.fixture

import android.app.Activity
import android.os.Bundle
import android.text.InputType
import android.widget.*
import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.ui.platform.ComposeView
import io.artemis.rum.*
import io.artemis.rum.android.ActivityRum
import io.artemis.rum.android.EncryptedFileSpool
import io.artemis.rum.android.WindowFrames
import java.net.URI

/** Internal synthetic fixture. Default collector is deliberately offline; no production credential. */
class FixtureActivity : ComponentActivity() {
    lateinit var rum: ArtemisRum
        private set
    lateinit var consent: Switch
        private set
    lateinit var viewAction: android.widget.Button
        private set
    private lateinit var status: TextView
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val offline = RumTransport { object : RumCall { override fun execute(): WireResponse = throw java.io.IOException("fixture offline"); override fun cancel() = Unit } }
        rum = ArtemisRum(RumConfig(URI("https://collector.invalid"), "p".repeat(32), "views-compose-fixture", "1", "1",
            setOf("ViewsScreen", "ComposeScreen", "view_tap", "compose_tap", "handled", "foreground", "background", "frames"),
            metricKeys = setOf("frame.duration_ms", "frame.dropped_reports")), offline, spool = EncryptedFileSpool(application, "views-compose"))
        val layout = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(24, 24, 24, 24) }
        layout.addView(TextView(this).apply { text = "Internal RUM fixture: Views and Compose" })
        layout.addView(TextView(this).apply { text = "SECRET_CANARY_visible_person@example.invalid" })
        layout.addView(EditText(this).apply { hint = "Password canary"; inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD; setText("SECRET_CANARY_password") })
        status = TextView(this)
        consent = Switch(this).apply {
            text = "RUM consent (off by default)"
            setOnCheckedChangeListener { _, enabled ->
                rum.setConsent(enabled)
                if (enabled) {
                    ActivityRum.install(application, rum, mapOf<Class<out Activity>, String>(FixtureActivity::class.java to "ViewsScreen"), "foreground", "background")
                    WindowFrames(window, rum, "frames")
                    rum.screen("ViewsScreen")
                }
                updateStatus()
            }
        }
        layout.addView(consent)
        viewAction = android.widget.Button(this).apply { text = "Record Views action"; setOnClickListener { rum.action("view_tap"); updateStatus() } }
        layout.addView(viewAction)
        layout.addView(android.widget.Button(this).apply { text = "Report handled error"; setOnClickListener { rum.error("handled"); updateStatus() } })
        layout.addView(ComposeView(this).apply { setContent { MaterialTheme { Column {
            Text("SECRET_CANARY_compose_person@example.invalid")
            Button(onClick = { rum.screen("ComposeScreen"); rum.action("compose_tap"); updateStatus() }) { Text("Record Compose action") }
        } } } })
        layout.addView(status)
        val scroll = ScrollView(this).apply {
            isFillViewport = true
            addView(layout)
            setOnApplyWindowInsetsListener { view, insets ->
                @Suppress("DEPRECATION")
                view.setPadding(insets.systemWindowInsetLeft, insets.systemWindowInsetTop, insets.systemWindowInsetRight, insets.systemWindowInsetBottom)
                insets
            }
        }
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = android.view.View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
        setContentView(scroll); updateStatus()
    }
    private fun updateStatus() { status.text = "Consent: ${rum.stats().consent}; queued: ${rum.stats().queuedEvents}; dropped: ${rum.stats().droppedEvents}" }
    override fun onDestroy() { rum.close(); super.onDestroy() }
}
