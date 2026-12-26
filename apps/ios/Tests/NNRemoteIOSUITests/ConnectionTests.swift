import XCTest

final class ConnectionTests: XCTestCase {
    @MainActor
    private func launch() -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["-dev.nnremote.ios.language", "en"]
        app.launch()
        XCTAssertTrue(app.buttons["scan"].waitForExistence(timeout: 8))
        return app
    }

    @MainActor
    func testCodeEntryAndRecovery() {
        let app = launch()
        let field = app.textFields["connection-code"]
        XCTAssertTrue(field.isHittable)
        field.tap()
        field.typeText("invalid")
        XCTAssertTrue(app.buttons["connect"].isHittable)
        app.buttons["connect"].tap()
        XCTAssertTrue(app.descendants(matching: .any)["connection-error"].waitForExistence(timeout: 3))
        app.buttons["clear-code"].tap()
        XCTAssertFalse(app.buttons["connect"].exists)
        XCTAssertFalse(app.descendants(matching: .any)["connection-error"].exists)
    }

    @MainActor
    func testSettingsPreserveDraft() {
        let app = launch()
        let field = app.textFields["connection-code"]
        field.tap()
        field.typeText("draft")
        app.buttons["settings"].tap()
        let done = app.buttons["settings-done"]
        XCTAssertTrue(done.waitForExistence(timeout: 4))
        XCTAssertFalse(app.textFields["relay-url"].exists)
        done.tap()
        XCTAssertTrue(field.waitForExistence(timeout: 4))
        XCTAssertEqual(field.value as? String, "draft")
    }

    @MainActor
    func testLandscapeKeepsBothEntryPointsVisible() {
        let app = launch()
        let device = XCUIDevice.shared
        let original = device.orientation
        defer { device.orientation = original }
        device.orientation = .landscapeLeft
        XCTAssertTrue(app.buttons["scan"].isHittable)
        XCTAssertTrue(app.textFields["connection-code"].isHittable)
        XCTAssertTrue(app.buttons["settings"].isHittable)
    }

    #if targetEnvironment(simulator)
    @MainActor
    func testScannerCanDismissWithoutCamera() {
        let app = launch()
        app.buttons["scan"].tap()
        let cancel = app.buttons["cancel-scan"]
        XCTAssertTrue(cancel.waitForExistence(timeout: 4))
        cancel.tap()
        XCTAssertTrue(app.textFields["connection-code"].waitForExistence(timeout: 4))
    }
    #endif
}
