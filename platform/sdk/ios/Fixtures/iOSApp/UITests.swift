import XCTest
final class ArtemisFixtureUITests: XCTestCase {
    func testUIKitSwiftUIAccountLifecycleAndPrivacy() {
        let app = XCUIApplication(); app.launch()
        func expect(_ id: String, _ value: String) {
            let label = app.staticTexts[id]
            let predicate = NSPredicate(format: "label == %@", value)
            expectation(for: predicate, evaluatedWith: label); waitForExpectations(timeout: 10); XCTAssertEqual(label.label, value)
        }
        app.buttons["default-probe"].tap(); expect("status", "DEFAULT_OFF_PASS")
        app.buttons["grant"].tap(); expect("status", "granted")
        app.textFields["private-input"].tap(); app.textFields["private-input"].typeText("TYPED_SECRET\n")
        app.buttons["uikit-route"].tap(); app.buttons["uikit-action"].tap(); expect("uikit-status", "UIKIT_PASS")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.buttons["swiftui-route"].tap(); app.buttons["swiftui-action"].tap(); expect("swiftui-status", "SWIFTUI_PASS")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.buttons["switch-account"].tap(); expect("status", "ACCOUNT_PASS")
        XCUIDevice.shared.press(.home); app.activate(); expect("status", "FOREGROUND_READY")
        print("AUDIT_GEOMETRY", app.buttons["audit"].frame, app.buttons["audit"].isHittable)
        app.buttons["audit"].coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap(); expect("status", "AUDIT_PASS")
        app.buttons["revoke"].tap(); expect("status", "REVOKE_PASS")
    }
}
