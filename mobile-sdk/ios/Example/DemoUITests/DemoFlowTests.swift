import XCTest

/// Drives the demo like a person would, so the SDK has real screens, taps, a failed
/// call, a handled error and a replay to send. The key comes from the environment
/// (TEST_RUNNER_ARTEMIS_APP_KEY), never from the source.
final class DemoFlowTests: XCTestCase {
    func testFlow() throws {
        let app = XCUIApplication()
        app.launchEnvironment["ARTEMIS_APP_KEY"] = ProcessInfo.processInfo.environment["ARTEMIS_APP_KEY"] ?? ""
        app.launch()
        XCTAssertTrue(app.buttons["btn_load_orders"].waitForExistence(timeout: 10))
        app.buttons["btn_load_orders"].tap()
        let status = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Orders:'")).firstMatch
        XCTAssertTrue(status.waitForExistence(timeout: 20))
        print("ARTEMIS-DEMO status:", status.label)
        // Three quick taps on the same spot: a rage tap.
        status.tap(); status.tap(); status.tap()
        app.buttons["Open detail"].tap()
        XCTAssertTrue(app.navigationBars["Order detail"].waitForExistence(timeout: 5))
        sleep(3)
        app.navigationBars.buttons.element(boundBy: 0).tap()
        sleep(2)
        // To the background and back: a warm start; the batch is written and sent.
        XCUIDevice.shared.press(.home)
        sleep(8)
        app.activate()
        sleep(12)
    }
}
