import XCTest
@testable import ArtemisMobile

final class PureLogicTests: XCTestCase {
    func testRedactRemovesPersonalData() {
        let out = Redact.text("budi@example.com 081234567890 Bearer abc.def token=xyz 12345678901")
        XCTAssertFalse(out.contains("budi@"))
        XCTAssertTrue(out.contains("[email]"))
        XCTAssertTrue(out.contains("[phone]"))
        XCTAssertTrue(out.contains("Bearer [redacted]"))
        XCTAssertTrue(out.contains("token=[redacted]"))
        XCTAssertTrue(out.contains("[number]"))
    }

    func testRouteGroupsIdentifiers() {
        XCTAssertEqual(Redact.route("https://api.x.co/api/orders/12345/items/550e8400-e29b-41d4-a716-446655440000?a=1#f"), "/api/orders/{id}/items/{id}")
        XCTAssertEqual(Redact.route("https://api.x.co"), "/")
        XCTAssertEqual(Redact.route("/graphql"), "/graphql")
        XCTAssertEqual(Redact.route("/u/budi@x.com/a1b2c3d4e5f6g7"), "/u/{id}/{id}")
    }

    func testHashIDMatchesAndroid() {
        // SHA-256("budi") first 8 bytes, lower-cased and trimmed first, as on Android.
        XCTAssertEqual(Redact.hashID(" Budi "), Redact.hashID("budi"))
        XCTAssertEqual(Redact.hashID("budi").count, 16)
        XCTAssertEqual(Redact.hashID(""), "")
    }

    func testGraphQL() {
        let op = GraphQL.operation(body: Data(#"{"operationName":"SubmitOrder","query":"mutation SubmitOrder($i: In!) { submit(i: $i) }"}"#.utf8))
        XCTAssertEqual(op, GraphQL.Operation(name: "SubmitOrder", type: "mutation"))
        XCTAssertEqual(GraphQL.operation(body: Data(#"{"query":"query GetOrder { order { id } }"}"#.utf8)), GraphQL.Operation(name: "GetOrder", type: "query"))
        let e = GraphQL.errors(body: Data(#"{"data":null,"errors":[{"message":"Order budi@x.com closed","extensions":{"code":"ORDER_CLOSED"}}]}"#.utf8))
        XCTAssertEqual(e?.count, 1)
        XCTAssertEqual(e?.code, "ORDER_CLOSED")
        XCTAssertEqual(e?.partial, false)
        XCTAssertTrue(e?.message.contains("[email]") ?? false)
        XCTAssertEqual(GraphQL.errors(body: Data(#"{"data":{"a":1}}"#.utf8))?.count, 0)
        XCTAssertNil(GraphQL.errors(body: Data("not json".utf8)))
    }

    func testDiffSendsOnlyChanges() {
        let a = Wireframe(id: 1, type: "shape", x: 0, y: 0, w: 10, h: 10, bg: 0xffffffff)
        let b = Wireframe(id: 2, type: "text", x: 0, y: 0, w: 10, h: 10, text: "x")
        var b2 = b; b2.text = "y"
        let c = Wireframe(id: 3, type: "shape", x: 0, y: 0, w: 5, h: 5)
        let d = Diff.of([a, b], [a, b2, c])
        XCTAssertEqual(d.added.map { $0.id }, [3])
        XCTAssertEqual(d.updated.map { $0.id }, [2])
        XCTAssertTrue(d.removed.isEmpty)
        XCTAssertEqual(d.order, [1, 2, 3])
        XCTAssertNil(Diff.of([a, b], [a, b2]).order)
        XCTAssertEqual(Diff.of([a, b], [b, a]).order, [2, 1])
        XCTAssertTrue(Diff.of([a], [a]).empty)
        XCTAssertEqual(Wireframe.color(0x80ff0000), "#ff000080")
    }

    func testPrivacy() {
        let p = ReplayPrivacy(text: .maskAllInputs, image: .maskLargeOnly)
        XCTAssertEqual(p.text("Hello world", field: .staticText, hidden: false), "Hello world")
        XCTAssertEqual(p.text("secret", field: .input, hidden: false), "xxxxxx")
        XCTAssertEqual(p.text("pw", field: .password, hidden: false), "xx")
        XCTAssertEqual(p.text("call 081234567890", field: .staticText, hidden: false), "call [phone]")
        XCTAssertEqual(ReplayPrivacy(text: .maskAll, image: .maskAll).text("a b", field: .staticText, hidden: false), "x x")
        XCTAssertTrue(p.keepImage(width: 24, height: 24))
        XCTAssertFalse(p.keepImage(width: 300, height: 200))
    }

    func testGzipIsValid() throws {
        let raw = Data(String(repeating: "artemis ", count: 200).utf8)
        let gz = try XCTUnwrap(Gzip.compress(raw))
        XCTAssertEqual(Array(gz.prefix(3)), [0x1f, 0x8b, 0x08])
        XCTAssertEqual(Gzip.crc32(Data("123456789".utf8)), 0xCBF43926)
        // The trailer carries CRC-32 and size, little-endian.
        let size = gz.suffix(4).withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }
        XCTAssertEqual(Int(UInt32(littleEndian: size)), raw.count)
        // Apple's .zlib is raw DEFLATE, which is what gzip carries.
        let body = gz.dropFirst(10).dropLast(8)
        let back = try (Data(body) as NSData).decompressed(using: .zlib) as Data
        XCTAssertEqual(back, raw)
    }

    func testOTLPJSONShape() throws {
        let record: [String: Any] = ["timeUnixNano": "1", "eventName": "app.start", "attributes": [Telemetry.kv("session.id", "s")]]
        let body = try XCTUnwrap(Telemetry.body(resource: ["service.name": "orders-ios", "os.name": "iOS"], records: [record]))
        let j = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: Any])
        let rl = try XCTUnwrap((j["resourceLogs"] as? [[String: Any]])?.first)
        let attrs = try XCTUnwrap((rl["resource"] as? [String: Any])?["attributes"] as? [[String: Any]])
        XCTAssertTrue(attrs.contains { $0["key"] as? String == "service.name" })
        XCTAssertNil(Telemetry.kvOrNil("x", ""))
        XCTAssertNil(Telemetry.kvOrNil("x", Double.nan))
        XCTAssertEqual((Telemetry.kvOrNil("x", 5)?["value"] as? [String: Any])?["intValue"] as? Int, 5)
        XCTAssertEqual((Telemetry.kvOrNil("x", true)?["value"] as? [String: Any])?["boolValue"] as? Bool, true)
    }

    func testSessionRenewsAfterInactivity() {
        var now = Date(timeIntervalSince1970: 1_000_000)
        let s = Session(sampleRate: 100, replayRate: 0, clock: { now })
        let first = s.touch()
        now += 60
        XCTAssertEqual(s.touch(), first)
        now += Session.inactivity + 1
        XCTAssertNotEqual(s.touch(), first)
        XCTAssertTrue(s.current.sampled)
        XCTAssertFalse(s.current.replay)
    }

    func testFeatureFlagsAndCrashContext() {
        XCTAssertEqual(Names.flag("new checkout"), "flag.new_checkout")
        XCTAssertEqual(Names.flag("flag.variant_b"), "flag.variant_b")
        XCTAssertNil(Names.flag("  "))
        let text = Names.crashContext(["user.email": "budi@example.com", "custom.region": "north\nsouth", "flag.new_checkout": "on", "bad=key": "x"], max: 1000)
        XCTAssertEqual(text, "g.custom.region=north south\ng.flag.new_checkout=on\ng.user.email=budi@example.com\n", "sorted, no line breaks, no key with =")
        XCTAssertEqual(Names.crashContext(["a": String(repeating: "x", count: 50)], max: 20), "", "what does not fit is left out")
    }

    #if canImport(UIKit)
    func testCrashCarriesTheRunsContext() {
        let c = CrashReporter.parseSignal("session=s1\nscreen=Cart\ng.user.email=budi@example.com\ng.flag.new_checkout=on\ng.geo.country.iso_code=ID\nsignal=5\n0 Demo 0x1 main + 4\n")
        XCTAssertEqual(c.context, ["user.email": "budi@example.com", "flag.new_checkout": "on", "geo.country.iso_code": "ID"])
        XCTAssertEqual(c.type, "SIGTRAP")
        XCTAssertEqual(c.stack, "0 Demo 0x1 main + 4", "context lines are not frames")
    }

    func testCrashStacksEndWithTheAppsBinaryImages() {
        let text = "session=s1\nsignal=11\n0 Demo 0x0000000104a2c2a4 Demo + 74404\nBinary Images:\n0x0000000104a20000 Demo <8F3E0C2A9B1D4E6F8A7B6C5D4E3F2A1B>\n"
        let c = CrashReporter.parseSignal(text)
        XCTAssertEqual(c.stack, "0 Demo 0x0000000104a2c2a4 Demo + 74404", "images are not frames")
        XCTAssertEqual(c.images, "Binary Images:\n0x0000000104a20000 Demo <8F3E0C2A9B1D4E6F8A7B6C5D4E3F2A1B>\n")
        let long = String(repeating: "9 Demo 0x0000000104a2c2a4 Demo + 74404\n", count: 1000)
        let sent = CrashReporter.withImages(long, c.images)
        XCTAssertTrue(sent.hasSuffix(c.images), "a long stack never cuts the images off")
        XCTAssertLessThanOrEqual(sent.utf8.count, 16_384 + 1)
        XCTAssertTrue(CrashReporter.withImages("0 Demo 0x1 main", c.images).contains("<8F3E0C2A9B1D4E6F8A7B6C5D4E3F2A1B>"), "Redact leaves a UUID alone")
        XCTAssertEqual(BinaryImages.line(address: 0x104a20000, name: "Demo", uuid: "AB"), "0x0000000104a20000 Demo <AB>")
        // The test host is an app: its own executable is listed with a UUID.
        let section = BinaryImages.section()
        if !section.isEmpty {
            XCTAssertTrue(section.hasPrefix("Binary Images:\n0x"))
            XCTAssertNotNil(section.range(of: "<[0-9A-F]{32}>", options: .regularExpression))
        }
    }

    func testBuildIdComesFromTheAppOrItsInfoPlist() {
        XCTAssertEqual(Names.build("812", plist: "900"), "812")
        XCTAssertEqual(Names.build("", plist: " 900 "), "900")
        XCTAssertEqual(Names.build("", plist: "$(ARTEMIS_BUILD)"), "", "an unresolved setting is no build")
    }

    func testCapturerNeverTrapsOnNonFiniteFrames() {
        XCTAssertEqual(Capturer.pixels(.nan, 3), 0)
        XCTAssertEqual(Capturer.pixels(.infinity, 3), 0)
        XCTAssertEqual(Capturer.pixels(1e300, 3), 1_000_000)
        XCTAssertEqual(Capturer.pixels(10.4, 3), 31)
        XCTAssertFalse(Capturer.finite(CGRect(x: CGFloat.nan, y: 0, width: 1, height: 1)))
        XCTAssertTrue(Capturer.finite(CGRect(x: 0, y: 0, width: 1, height: 1)))
    }

    func testSignalCrashFile() {
        let text = "session=abc\nscreen=Checkout\nsignal=5\n0 ArtemisMobile 0x1 CrashState.onSignal\n1 libsystem_platform.dylib 0x2 _sigtramp\n2 Orders 0x3 Orders + 100\n"
        let c = CrashReporter.parseSignal(text)
        XCTAssertEqual(c.session, "abc")
        XCTAssertEqual(c.screen, "Checkout")
        XCTAssertEqual(c.type, "SIGTRAP")
        XCTAssertEqual(c.stack, "2 Orders 0x3 Orders + 100")
    }
    #endif

    func testNamesGoUnderCustom() {
        XCTAssertEqual(Names.attribute("region"), "custom.region")
        XCTAssertEqual(Names.attribute("team.code"), "custom.team_code")
        XCTAssertEqual(Names.attribute("custom.plan"), "custom.plan")
        XCTAssertEqual(Names.attribute("user.role"), "user.role")
        XCTAssertNil(Names.attribute("  "))
        XCTAssertEqual(Names.event("checkout.submit"), "custom.checkout.submit")
        XCTAssertEqual(Names.event("custom.checkout.submit"), "custom.checkout.submit")
        XCTAssertEqual(Names.event("journey.step"), "journey.step")
        XCTAssertEqual(Names.event("a b"), "custom.a_b")
        let attrs = Names.eventAttributes(["outcome": "failure", "error.type": "X", "cart size": 3, "custom.region": "north"])
        XCTAssertEqual(Set(attrs.keys), ["outcome", "error.type", "custom.cart_size", "custom.region"])
        XCTAssertEqual(Names.endpoint("", plist: "https://h/artemis/mobile/"), "https://h/artemis/mobile")
        XCTAssertEqual(Names.endpoint("https://built", plist: "https://plist"), "https://built")
    }

    func testRemoteConfigIsReadSafely() {
        let r = Remote.parse(Data(#"""
        {"disabled":true,"session_sample_rate":0.25,"replay_sample_rate":2,"mask_all_text":true,
         "batch_interval_seconds":30,"first_party_hosts":["*.example.com","bad host"],
         "endpoints":["https://intake.example.com/artemis/mobile/","http://plain.example.com"]}
        """#.utf8))
        XCTAssertTrue(r.disabled)
        XCTAssertEqual(r.sessionSampleRate, 0.25)
        XCTAssertNil(r.replaySampleRate, "a rate above 1 is ignored")
        XCTAssertTrue(r.maskAllText)
        XCTAssertEqual(r.batchIntervalSeconds, 30)
        XCTAssertEqual(r.firstPartyHosts, ["*.example.com"])
        XCTAssertEqual(r.endpoints, ["https://intake.example.com/artemis/mobile"])
        XCTAssertEqual(Remote.parse(Data("{}".utf8)), Remote())
        XCTAssertEqual(Remote.parse(Data("not json".utf8)), Remote())
        XCTAssertNil(Remote.parse(Data(#"{"batch_interval_seconds":1}"#.utf8)).batchIntervalSeconds)
        XCTAssertNil(Remote.parse(Data(#"{"session_sample_rate":true}"#.utf8)).sessionSampleRate)
    }

    func testAutoStartReadsInfoPlist() {
        XCTAssertNil(AutoStart.config(release: [:]), "no key, no start")
        XCTAssertNil(AutoStart.config(release: ["ArtemisAppKey": "$(ARTEMIS_APP_KEY)"]), "an unresolved build setting is no key")
        XCTAssertNil(AutoStart.config(release: ["ArtemisAppKey": "k", "ArtemisAutoStart": "NO"]), "the app starts in code")
        XCTAssertNil(AutoStart.config(release: ["ArtemisAppKey": "k", "ArtemisAutoStart": false]))
        let c = AutoStart.config(release: [
            "ArtemisAppKey": " k1 ", "ArtemisEndpoint": "https://intake.example.com/artemis/mobile", "CFBundleName": "Orders App",
            "CFBundleShortVersionString": "2.4.1", "ArtemisEnvironment": "prod", "ArtemisBuild": "", "ArtemisFirstPartyHosts": "api.example.com, *.example.com",
            "ArtemisTextPrivacy": "mask_all_inputs", "ArtemisTrackingConsent": "NO",
        ])
        XCTAssertEqual(c?.appKey, "k1")
        XCTAssertEqual(c?.serviceName, "orders-app")
        XCTAssertEqual(c?.version, "2.4.1")
        XCTAssertEqual(c?.environment, "prod")
        XCTAssertEqual(c?.build, "")
        XCTAssertEqual(c?.firstPartyHosts, ["api.example.com", "*.example.com"])
        XCTAssertEqual(c?.trackingConsent, false)
        XCTAssertEqual(c?.endpoint, "https://intake.example.com/artemis/mobile")
        if case .maskAllInputs = c!.textPrivacy {} else { XCTFail("text privacy") }
        XCTAssertEqual(AutoStart.config(release: ["ArtemisAppKey": "k", "ArtemisService": "orders-ios", "ArtemisFirstPartyHosts": ["a.example.com", ""]])?.firstPartyHosts, ["a.example.com"])
        XCTAssertEqual(AutoStart.config(release: ["ArtemisAppKey": "k", "ArtemisService": "orders-ios"])?.serviceName, "orders-ios")
        XCTAssertEqual(AutoStart.config(release: ["ArtemisAppKey": "k"])?.endpoint, AutoStart.defaultEndpoint, "the public intake when unset")
    }

    func testADebugBuildStaysQuietUnlessAsked() {
        XCTAssertNil(AutoStart.config(["ArtemisAppKey": "k"], debugBuild: true))
        XCTAssertNotNil(AutoStart.config(["ArtemisAppKey": "k", "ArtemisDebug": "YES"], debugBuild: true))
        XCTAssertNotNil(AutoStart.config(["ArtemisAppKey": "k"], debugBuild: false))
    }
}

extension AutoStart {
    /// The tests read Info.plist as a Release build would.
    static func config(release info: [String: Any]) -> ArtemisConfig? { config(info, debugBuild: false) }
}
