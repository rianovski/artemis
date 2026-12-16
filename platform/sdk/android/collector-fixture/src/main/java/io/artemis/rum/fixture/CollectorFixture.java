package io.artemis.rum.fixture;

import io.artemis.rum.*;
import io.artemis.rum.okhttp.RumInterceptor;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import java.net.URI;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Set;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

/** Internal synthetic fixture. TLS uses normal JVM trust; credentials are never printed. */
public final class CollectorFixture {
    private static String required(String name) {
        String value = System.getenv(name);
        if (value == null || value.isBlank()) throw new IllegalArgumentException("Missing " + name);
        return value;
    }
    public static void main(String[] args) throws Exception {
        URI endpoint = URI.create(required("ARTEMIS_RUM_ENDPOINT"));
        Path keyFile = Path.of(required("ARTEMIS_RUM_PUBLIC_KEY_FILE"));
        if (Files.size(keyFile) > 1024) throw new IllegalArgumentException("Project key file bound");
        String key = Files.readString(keyFile).strip();
        String backend = System.getenv("ARTEMIS_RUM_BACKEND_URL");
        URI target = backend == null ? null : URI.create(backend);
        if (target != null && (!"https".equals(target.getScheme()) || target.getHost() == null || target.getRawUserInfo() != null))
            throw new IllegalArgumentException("Backend fixture requires HTTPS with no userinfo");
        AtomicReference<String> sessionId = new AtomicReference<>();
        CollectorHttpTransport collector = new CollectorHttpTransport();
        RumTransport observed = request -> {
            String session = request.getHeaders().get("X-Artemis-Session-Id");
            if (session != null) sessionId.set(session);
            return collector.newCall(request);
        };
        RumConfig config = new RumConfig(endpoint, key, "android-java-fixture", "1.0.0", "fixture-1",
            Set.of("Home", "checkout", "handled_failure", "startup", "/fixture/backend"),
            Set.of("startup.duration_ms"), target == null ? Set.of() : Set.of(target.getHost()));
        ArtemisRum sdk = new ArtemisRum(config, observed);
        try {
            if (sdk.screen("Home")) throw new IllegalStateException("Consent gate failure");
            sdk.setConsent(true);
            sdk.screen("Home"); sdk.action("checkout"); sdk.error("handled_failure"); sdk.metric("startup", "startup.duration_ms", 12.0);
            if (sdk.screen("SECRET_CANARY_android_fixture@example.invalid")) throw new IllegalStateException("Privacy allowlist failure");
            if (target != null) {
                OkHttpClient http = new OkHttpClient.Builder().callTimeout(5, TimeUnit.SECONDS)
                    .addNetworkInterceptor(new RumInterceptor(sdk, url -> url.host().equals(target.getHost()) ? "/fixture/backend" : null)).build();
                try (var response = http.newCall(new Request.Builder().url(target.toString()).build()).execute()) {
                    if (!response.isSuccessful()) throw new IllegalStateException("Backend fixture status " + response.code());
                }
                http.connectionPool().evictAll(); http.dispatcher().executorService().shutdown();
            }
            for (int attempt = 0; attempt < 8 && sdk.stats().getQueuedEvents() != 0; attempt++) {
                if (!sdk.flush().get(10, TimeUnit.SECONDS)) throw new IllegalStateException("Collector did not acknowledge fixture attempt");
            }
            if (sdk.stats().getQueuedEvents() != 0 || sessionId.get() == null) throw new IllegalStateException("Fixture queue not acknowledged");
            long sent = sdk.stats().getSentEvents();
            sdk.setConsentAsync(false).get(5, TimeUnit.SECONDS);
            if (sdk.action("checkout")) throw new IllegalStateException("Revocation gate failure");
            System.out.println("{\"platform\":\"android\",\"session_id\":\"" + sessionId.get() + "\",\"sent_events\":" + sent + ",\"backend_request\":" + (target != null) + ",\"consent_revoked\":true}");
        } finally { sdk.closeAsync().get(5, TimeUnit.SECONDS); }
    }
}
