package com.example.artemis.gradle;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;

import java.util.List;
import java.util.Map;
import org.gradle.api.Project;
import org.gradle.testfixtures.ProjectBuilder;
import org.junit.Test;

public class ArtemisPluginTest {
    @Test
    public void theExtensionBecomesTheResourcesTheSdkReads() {
        Project project = ProjectBuilder.builder().build();
        ArtemisExtension ext = project.getExtensions().create("artemis", ArtemisExtension.class);
        ext.getAppKey().set(" k1 ");
        ext.getEnvironment().set("prod");
        ext.getEndpoint().set("");
        ext.getFirstPartyHosts().set(List.of("api.example.com", "*.example.com"));
        ext.getTrackingConsent().set(false);
        Map<String, String> got = ArtemisPlugin.values(ext);
        assertEquals("k1", got.get("artemis_app_key"));
        assertEquals("prod", got.get("artemis_environment"));
        assertEquals("api.example.com,*.example.com", got.get("artemis_first_party_hosts"));
        assertEquals("false", got.get("artemis_tracking_consent"));
        assertFalse("an empty value is left out", got.containsKey("artemis_endpoint"));
    }
}
