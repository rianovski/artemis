package com.example.artemis.gradle;

import com.android.build.api.instrumentation.FramesComputationMode;
import com.android.build.api.instrumentation.InstrumentationScope;
import com.android.build.api.variant.ApplicationAndroidComponentsExtension;
import com.android.build.api.variant.ResValue;
import java.util.UUID;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.gradle.api.GradleException;
import org.gradle.api.Plugin;
import org.gradle.api.Project;

/** Installs Artemis Mobile in an Android application: see {@link ArtemisExtension}. */
public class ArtemisPlugin implements Plugin<Project> {
    @Override
    public void apply(Project project) {
        ArtemisExtension ext = project.getExtensions().create("artemis", ArtemisExtension.class);
        ext.getOkhttp().convention(true);
        ext.getDebug().convention(false);
        ext.getBuild().convention(project.getProviders().environmentVariable("BUILD_BUILDID"));
        ext.getUploadMapping().convention(true);
        ext.getSymbolsUrl().convention(SYMBOLS_URL);
        boolean[] android = {false};
        project.getPluginManager().withPlugin("com.android.application", plugin -> {
            android[0] = true;
            ApplicationAndroidComponentsExtension components = project.getExtensions().getByType(ApplicationAndroidComponentsExtension.class);
            components.onVariants(components.selector().all(), variant -> {
                boolean quiet = "debug".equals(variant.getBuildType()) && !ext.getDebug().get();
                Map<String, String> config = values(ext);
                String key = config.get("artemis_app_key");
                boolean upload = !quiet && key != null && variant.isMinifyEnabled() && ext.getUploadMapping().get();
                if (upload && !config.containsKey("artemis_build")) {
                    // No CI build id: one made here ties this build to its mapping.
                    config.put("artemis_build", UUID.randomUUID().toString());
                }
                if (upload) MappingUpload.register(project, variant, key, config.get("artemis_build"), ext.getSymbolsUrl().get());
                for (Map.Entry<String, String> e : config.entrySet()) {
                    // Without a key the SDK does nothing: a debug build stays quiet.
                    if (quiet && e.getKey().equals("artemis_app_key")) continue;
                    variant.getResValues().put(variant.makeResValueKey("string", e.getKey()), new ResValue(e.getValue(), "Artemis Mobile (com.example.artemis)"));
                }
                if (ext.getOkhttp().get()) {
                    variant.getInstrumentation().transformClassesWith(OkHttpVisitorFactory.class, InstrumentationScope.ALL, params -> kotlin.Unit.INSTANCE);
                    variant.getInstrumentation().setAsmFramesComputationMode(FramesComputationMode.COMPUTE_FRAMES_FOR_INSTRUMENTED_METHODS);
                }
            });
        });
        project.afterEvaluate(p -> {
            if (!android[0]) throw new GradleException("com.example.artemis goes in an Android application module (com.android.application)");
        });
    }

    static final String SYMBOLS_URL = "https://console.example.com/api/public/artemis/mobile/symbols";

    /** The resources the SDK reads (AutoConfig in the library); unset values are left out. */
    static Map<String, String> values(ArtemisExtension ext) {
        Map<String, String> out = new LinkedHashMap<>();
        put(out, "artemis_app_key", ext.getAppKey().getOrNull());
        put(out, "artemis_endpoint", ext.getEndpoint().getOrNull());
        put(out, "artemis_environment", ext.getEnvironment().getOrNull());
        put(out, "artemis_build", ext.getBuild().getOrNull());
        put(out, "artemis_service", ext.getService().getOrNull());
        List<String> hosts = ext.getFirstPartyHosts().getOrNull();
        if (hosts != null && !hosts.isEmpty()) put(out, "artemis_first_party_hosts", String.join(",", hosts));
        put(out, "artemis_text_privacy", ext.getTextPrivacy().getOrNull());
        Boolean consent = ext.getTrackingConsent().getOrNull();
        if (consent != null) put(out, "artemis_tracking_consent", consent.toString());
        return out;
    }

    private static void put(Map<String, String> out, String key, String value) {
        if (value != null && !value.trim().isEmpty()) out.put(key, value.trim());
    }
}
