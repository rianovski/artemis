package com.example.artemis.gradle;

import org.gradle.api.provider.ListProperty;
import org.gradle.api.provider.Property;

/**
 * {@code artemis { appKey = "…"; environment = "prod" }} in the app's build.gradle.kts.
 * Every value is optional except the key; without a key the SDK does nothing.
 */
public abstract class ArtemisExtension {
    /** The app's key from Observability (Manage Observability › Workspaces). */
    public abstract Property<String> getAppKey();

    /** The intake address; the SDK's default (the public intake) when unset. */
    public abstract Property<String> getEndpoint();

    public abstract Property<String> getEnvironment();

    /**
     * The build id that ties a crash to its R8 mapping: Azure DevOps' BUILD_BUILDID
     * when unset, else one the plugin makes for each configured build.
     */
    public abstract Property<String> getBuild();

    public abstract Property<String> getService();

    /** Hosts whose requests carry traceparent (the app's own APIs). */
    public abstract ListProperty<String> getFirstPartyHosts();

    /** mask_all (default), mask_all_inputs or mask_sensitive_inputs. */
    public abstract Property<String> getTextPrivacy();

    /** false for apps that ask people first, then ArtemisMobile.setTrackingConsent(true). */
    public abstract Property<Boolean> getTrackingConsent();

    /**
     * true: debug builds send too. By default only non-debug builds get the key,
     * so a developer's runs send nothing and the key can sit in the build file.
     */
    public abstract Property<Boolean> getDebug();

    /**
     * true (default): a minified build's R8 mapping is uploaded right after R8,
     * so crash stacks read with class, method and line. false: publish it from
     * the pipeline as artifact artemis-r8-mapping instead.
     */
    public abstract Property<Boolean> getUploadMapping();

    /** Where mappings go; Artemis Insight unless set. */
    public abstract Property<String> getSymbolsUrl();

    /** false: OkHttp clients are left alone (add ArtemisMobile.interceptor() by hand). */
    public abstract Property<Boolean> getOkhttp();
}
