package com.example.artemis.mobile

/** How much text the session replay keeps (Datadog's text-and-input privacy). */
enum class TextPrivacy {
    /** Every text is replaced by same-length placeholder characters. */
    MASK_ALL,

    /** Static text stays; everything a person types is masked. */
    MASK_ALL_INPUTS,

    /** Only password, email, phone and similar fields are masked. */
    MASK_SENSITIVE_INPUTS,
}

/** What the replay keeps of images. */
enum class ImagePrivacy {
    /** Every image is a placeholder. */
    MASK_ALL,

    /** Images larger than 100 dp on either side are placeholders; icons stay. */
    MASK_LARGE_ONLY,

    MASK_NONE,
}

enum class TouchPrivacy { SHOW, HIDE }

/**
 * Everything an app sets once, in `Application.onCreate`.
 *
 * @param endpoint the intake, e.g. `https://intake.example.com/artemis/mobile`. Pass it
 *   from a build setting (`BuildConfig`), or leave it empty to read the manifest's
 *   `com.example.artemis.endpoint` meta-data. Addresses set in Artemis Insight are tried first.
 * @param appKey the app's key from the platform team; it only allows sending
 *   and is treated as public (an APK can be unpacked).
 * @param firstPartyHosts hosts whose requests carry a W3C `traceparent`, so a
 *   request joins its backend trace. Other hosts never see the header.
 */
data class ArtemisConfig(
    val endpoint: String,
    val appKey: String,
    val serviceName: String,
    val version: String,
    val environment: String = "",
    val build: String = "",
    val sessionSampleRate: Float = 100f,
    val replaySampleRate: Float = 100f,
    val replayEnabled: Boolean = true,
    val textPrivacy: TextPrivacy = TextPrivacy.MASK_ALL,
    val imagePrivacy: ImagePrivacy = ImagePrivacy.MASK_LARGE_ONLY,
    val touchPrivacy: TouchPrivacy = TouchPrivacy.SHOW,
    val firstPartyHosts: Set<String> = emptySet(),
    /** Header carrying the GraphQL operation name, when the app's client sets one. */
    val graphQlOperationHeader: String = "X-APOLLO-OPERATION-NAME",
    /** Starts with consent granted; an app that asks people first passes false. */
    val trackingConsent: Boolean = true,
    /**
     * City and region from the last location fix the device already holds, only when the
     * app already has a location permission. The SDK never asks for one and never sends a
     * coordinate. Country comes from the mobile network either way.
     */
    val collectLocation: Boolean = true,
)
