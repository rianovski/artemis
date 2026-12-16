import Foundation

/// How much text the session replay keeps (the same choices as the Android SDK).
public enum TextPrivacy {
    /// Every text is replaced by same-length placeholder characters.
    case maskAll
    /// Static text stays; everything a person types is masked.
    case maskAllInputs
    /// Only password, email, phone and similar fields are masked.
    case maskSensitiveInputs
}

/// What the replay keeps of images.
public enum ImagePrivacy {
    /// Every image is a placeholder.
    case maskAll
    /// Images larger than 100 pt on either side are placeholders; icons stay.
    case maskLargeOnly
    case maskNone
}

public enum TouchPrivacy { case show, hide }

/// Everything an app sets once, before the first screen shows.
///
/// - `endpoint`: the intake, e.g. `https://intake.example.com/artemis/mobile`. Pass it
///   from a build setting, or leave it empty to read the app's Info.plist `ArtemisEndpoint`
///   (`$(ARTEMIS_ENDPOINT)`). Addresses set in Artemis Insight are tried first.
/// - `appKey`: the app's key from Observability; it only allows sending and is
///   treated as public (an app binary can be unpacked).
/// - `firstPartyHosts`: hosts whose requests carry a W3C `traceparent`, so a
///   request joins its backend trace. Other hosts never see the header.
public struct ArtemisConfig {
    public var endpoint: String
    public var appKey: String
    public var serviceName: String
    public var version: String
    public var environment: String
    public var build: String
    public var sessionSampleRate: Double
    public var replaySampleRate: Double
    public var replayEnabled: Bool
    public var textPrivacy: TextPrivacy
    public var imagePrivacy: ImagePrivacy
    public var touchPrivacy: TouchPrivacy
    public var firstPartyHosts: Set<String>
    /// Header carrying the GraphQL operation name, when the app's client sets one.
    public var graphQLOperationHeader: String
    /// Starts with consent granted; an app that asks people first passes false.
    public var trackingConsent: Bool
    /// City and region from the location the device already holds, only when the app
    /// already has location permission. The SDK never asks for it and never sends a
    /// coordinate.
    public var collectLocation: Bool

    public init(
        endpoint: String,
        appKey: String,
        serviceName: String,
        version: String = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "",
        environment: String = "",
        build: String = "",
        sessionSampleRate: Double = 100,
        replaySampleRate: Double = 100,
        replayEnabled: Bool = true,
        textPrivacy: TextPrivacy = .maskAll,
        imagePrivacy: ImagePrivacy = .maskLargeOnly,
        touchPrivacy: TouchPrivacy = .show,
        firstPartyHosts: Set<String> = [],
        graphQLOperationHeader: String = "X-APOLLO-OPERATION-NAME",
        trackingConsent: Bool = true,
        collectLocation: Bool = true
    ) {
        self.endpoint = endpoint
        self.appKey = appKey
        self.serviceName = serviceName
        self.version = version
        self.environment = environment
        self.build = build
        self.sessionSampleRate = sessionSampleRate
        self.replaySampleRate = replaySampleRate
        self.replayEnabled = replayEnabled
        self.textPrivacy = textPrivacy
        self.imagePrivacy = imagePrivacy
        self.touchPrivacy = touchPrivacy
        self.firstPartyHosts = firstPartyHosts
        self.graphQLOperationHeader = graphQLOperationHeader
        self.trackingConsent = trackingConsent
        self.collectLocation = collectLocation
    }
}
