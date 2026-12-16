package com.example.artemis.mobile

import com.example.artemis.mobile.replay.Diff
import com.example.artemis.mobile.replay.Privacy
import com.example.artemis.mobile.replay.Wireframe
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PureLogicTest {
    @Test fun routes_lose_host_query_and_ids() {
        assertEquals("/graphql", Redact.route("https://api.example.com/graphql?x=1#f"))
        assertEquals("/api/orders/{id}/items", Redact.route("https://h/api/orders/12345/items"))
        assertEquals("/v1/orders/{id}", Redact.route("/v1/orders/3f2b1c4d-1111-2222-3333-444455556666"))
        assertEquals("/files/{id}", Redact.route("/files/a1b2c3d4e5f6a7b8c9"))
        assertEquals("/", Redact.route("https://h"))
    }

    @Test fun text_loses_personal_data() {
        val s = Redact.text("user budi@example.com phone 081234567890 token=abc.def Bearer xyz nik 3174012345678901")
        assertFalse(s.contains("budi@"))
        assertFalse(s.contains("081234567890"))
        assertFalse(s.contains("abc.def"))
        assertFalse(s.contains("xyz"))
        assertFalse(s.contains("3174012345678901"))
        assertTrue(s.contains("[email]"))
    }

    @Test fun user_ids_are_hashed_stably() {
        val a = Redact.hashId("Budi@example.com ")
        assertEquals(a, Redact.hashId("budi@example.com"))
        assertEquals(16, a.length)
        assertFalse(a.contains("budi"))
    }

    @Test fun privacy_masks_by_level() {
        val all = Privacy(TextPrivacy.MASK_ALL, ImagePrivacy.MASK_ALL, 2f)
        assertEquals("xxxx xx", all.text("Halo ya", Privacy.Field.STATIC, false))
        val inputs = Privacy(TextPrivacy.MASK_ALL_INPUTS, ImagePrivacy.MASK_LARGE_ONLY, 2f)
        assertEquals("Simpan", inputs.text("Simpan", Privacy.Field.STATIC, false))
        assertEquals("xxxxx", inputs.text("B1234", Privacy.Field.INPUT, false))
        val sensitive = Privacy(TextPrivacy.MASK_SENSITIVE_INPUTS, ImagePrivacy.MASK_NONE, 2f)
        assertEquals("B1234", sensitive.text("B1234", Privacy.Field.INPUT, false))
        assertEquals("xxxxxx", sensitive.text("rahasi", Privacy.Field.PASSWORD, false))
        assertEquals("xxx", sensitive.text("abc", Privacy.Field.STATIC, true))
        // Kept text still loses contact details.
        assertFalse(sensitive.text("call 081234567890", Privacy.Field.STATIC, false)!!.contains("0812"))
        assertTrue(inputs.keepImage(100, 100)) // 50 dp
        assertFalse(inputs.keepImage(400, 100)) // 200 dp
        assertFalse(all.keepImage(10, 10))
    }

    @Test fun diff_sends_only_changes() {
        val a = Wireframe(1, "shape", 0, 0, 10, 10, bg = 0xffffffff.toInt())
        val b = Wireframe(2, "text", 0, 0, 10, 10, text = "x")
        val b2 = b.copy(text = "y")
        val c = Wireframe(3, "shape", 0, 0, 5, 5)
        val d = Diff.of(listOf(a, b), listOf(a, b2, c))
        assertEquals(listOf(3L), d.added.map { it.id })
        assertEquals(listOf(2L), d.updated.map { it.id })
        assertTrue(d.removed.isEmpty())
        // An added element needs its place in the paint order; an update alone does not.
        assertEquals(listOf(1L, 2L, 3L), d.order)
        assertNull(Diff.of(listOf(a, b), listOf(a, b2)).order)
        val swapped = Diff.of(listOf(a, b), listOf(b, a))
        assertEquals(listOf(2L, 1L), swapped.order)
        assertTrue(Diff.of(listOf(a), listOf(a.copy())).empty)
        assertEquals("#ff000080", Wireframe.color(0x80ff0000.toInt()))
    }

    @Test fun graphql_bodies_and_errors() {
        val op = ArtemisInterceptor.parseGraphQlBody("""{"operationName":"SubmitOrder","query":"mutation SubmitOrder(${'$'}i: In!) { submit(i: ${'$'}i) }"}""")
        assertEquals("SubmitOrder", op.operation)
        assertEquals("mutation", op.type)
        val q = ArtemisInterceptor.parseGraphQlBody("""{"query":"query GetOrder { order { id } }"}""")
        assertEquals("GetOrder", q.operation)
        assertEquals("query", q.type)
        val e = ArtemisInterceptor.parseGraphQlErrors("""{"data":null,"errors":[{"message":"Order budi@x.com already closed","extensions":{"code":"ORDER_CLOSED"}}]}""")!!
        assertEquals(1, e.count)
        assertEquals("ORDER_CLOSED", e.code)
        assertFalse(e.partial)
        assertFalse(e.message.contains("budi@"))
        val ok = ArtemisInterceptor.parseGraphQlErrors("""{"data":{"a":1}}""")!!
        assertEquals(0, ok.count)
        val partial = ArtemisInterceptor.parseGraphQlErrors("""{"data":{"a":1},"errors":[{"message":"x"}]}""")!!
        assertTrue(partial.partial)
        assertEquals("GRAPHQL_ERROR", partial.code)
    }

    @Test fun sessions_renew_after_inactivity_and_max_length() {
        var now = 1_000_000L
        val s = Session(100f, 100f, clock = { now })
        val first = s.touch()
        now += 60_000
        assertEquals(first, s.touch())
        now += Session.INACTIVITY_MS + 1
        val second = s.touch()
        assertNotEquals(first, second)
        repeat(30) { now += 10 * 60_000; s.touch() }
        assertNotEquals(second, s.touch())
        assertTrue(s.sampled)
        assertFalse(Session(0f, 100f, clock = { now }).apply { touch() }.sampled)
    }
}

class NamesAndRemoteConfigTest {
    @Test fun attributes_and_events_go_under_custom() {
        assertEquals("custom.region", Names.attribute("region"))
        assertEquals("custom.team_code", Names.attribute("team.code"))
        assertEquals("custom.plan", Names.attribute("custom.plan"))
        assertEquals("user.role", Names.attribute("user.role"))
        assertNull(Names.attribute("  "))
        assertEquals("custom.checkout.submit", Names.event("checkout.submit"))
        assertEquals("custom.checkout.submit", Names.event("custom.checkout.submit"))
        assertEquals("journey.step", Names.event("journey.step"))
        assertEquals("custom.a_b", Names.event("a b"))
        val attrs = Names.eventAttributes(mapOf("outcome" to "failure", "error.type" to "X", "cart size" to 3, "custom.region" to "north"))
        assertEquals(mapOf("outcome" to "failure", "error.type" to "X", "custom.cart_size" to 3, "custom.region" to "north"), attrs)
        assertEquals("https://h/artemis/mobile", Names.endpoint("", "https://h/artemis/mobile/"))
        assertEquals("https://built", Names.endpoint("https://built", "https://manifest"))
    }

    @Test fun remote_config_is_read_safely() {
        val r = Remote.parse("""{"disabled":true,"session_sample_rate":0.25,"replay_sample_rate":2,"mask_all_text":true,
            "batch_interval_seconds":30,"first_party_hosts":["*.example.com","bad host"],
            "endpoints":["https://intake.example.com/artemis/mobile/","http://plain.example.com"]}""")
        assertTrue(r.disabled)
        assertEquals(0.25f, r.sessionSampleRate!!, 0f)
        assertNull("a rate above 1 is ignored", r.replaySampleRate)
        assertTrue(r.maskAllText)
        assertEquals(30, r.batchIntervalSeconds)
        assertEquals(listOf("*.example.com"), r.firstPartyHosts)
        assertEquals(listOf("https://intake.example.com/artemis/mobile"), r.endpoints)
        assertEquals(Remote(), Remote.parse("{}"))
        assertEquals(Remote(), Remote.parse("not json"))
        assertNull(Remote.parse("""{"batch_interval_seconds":1}""").batchIntervalSeconds)
    }

    @Test
    fun featureFlagsAreTheirOwnNames() {
        assertEquals("flag.new_checkout", Names.flag("new checkout"))
        assertEquals("flag.variant_b", Names.flag("flag.variant_b"))
        assertNull(Names.flag("  "))
        assertEquals("a flag is not an attribute", "custom.new_checkout", Names.attribute("new checkout"))
    }

    @Test
    fun autoStartReadsTheAppsConfiguration() {
        assertNull("no key, no start", AutoConfig.of("id.acme.orders", "2.4.1") { null })
        assertNull("an unresolved placeholder is no key", AutoConfig.of("id.acme.orders", "2.4.1") { if (it == "app_key") "\${artemisAppKey}" else null })
        assertNull("the app starts in code", AutoConfig.of("id.acme.orders", "2.4.1") { mapOf("app_key" to "k", "auto_start" to "false")[it] })
        val values = mapOf("app_key" to " k1 ", "environment" to "prod", "build" to "777", "first_party_hosts" to "api.example.com, *.example.com",
            "text_privacy" to "mask_all_inputs", "tracking_consent" to "false")
        val c = AutoConfig.of("id.acme.orders", "2.4.1") { values[it] }!!
        assertEquals("k1", c.appKey)
        assertEquals("id.acme.orders", c.serviceName)
        assertEquals("2.4.1", c.version)
        assertEquals("prod", c.environment)
        assertEquals("777", c.build)
        assertEquals(setOf("api.example.com", "*.example.com"), c.firstPartyHosts)
        assertEquals(TextPrivacy.MASK_ALL_INPUTS, c.textPrivacy)
        assertFalse(c.trackingConsent)
        assertEquals(AutoConfig.DEFAULT_ENDPOINT, c.endpoint)
    }

    @Test
    fun theOkHttpHookAddsTheInterceptorOnce() {
        val builder = okhttp3.OkHttpClient.Builder()
        ArtemisOkHttp.instrument(builder)
        ArtemisOkHttp.instrument(builder)
        assertEquals(1, builder.interceptors().count { it is ArtemisInterceptor })
        val manual = okhttp3.OkHttpClient.Builder().addInterceptor(ArtemisMobile.interceptor())
        ArtemisOkHttp.instrument(manual)
        assertEquals("an app on 0.3 that added it by hand keeps one", 1, manual.interceptors().count { it is ArtemisInterceptor })
    }
}
