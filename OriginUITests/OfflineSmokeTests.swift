import XCTest

/// 在独立模拟器上检查无账号启动与添加页，不依赖外部媒体服务器。
@MainActor
final class OfflineSmokeTests: XCTestCase {
    func testWelcomeAndManualServerForm() {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launch()
        let addButton = app.buttons["添加媒体服务器"]
        XCTAssertTrue(addButton.waitForExistence(timeout: 15))
        addButton.tap()
        let manual = app.buttons["manual-jellyfin"]
        XCTAssertTrue(manual.waitForExistence(timeout: 5))
        manual.tap()
        let host = app.textFields["server-host"]
        XCTAssertTrue(host.waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["连接"].isEnabled)
        host.tap()
        host.typeText("127.0.0.1")
        let username = app.textFields["username"]
        XCTAssertTrue(username.exists)
        username.tap()
        username.typeText("review")
        XCTAssertTrue(app.buttons["连接"].isEnabled)
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = "添加服务器表单"
        attachment.lifetime = .keepAlways
        add(attachment)
        app.terminate()
    }
}
