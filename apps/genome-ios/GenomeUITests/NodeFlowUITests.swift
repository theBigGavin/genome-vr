import XCTest

private struct MissingEnvironmentVariable: Error, CustomStringConvertible {
    let name: String

    var description: String {
        "缺少 \(name) 环境变量，无法执行真实节点验收"
    }
}

final class NodeFlowUITests: XCTestCase {
    @MainActor
    func testConfigureAndConnectRealNode() throws {
        let app = XCUIApplication()
        for name in ["GENOME_TEST_GATEWAY", "GENOME_TEST_FRPC_SECRET", "GENOME_TEST_FRPS_TOKEN"] {
            app.launchEnvironment[name] = try required(name)
        }
        app.launch()

        let settings = app.buttons["节点设置"]
        if !app.textFields["node-name-field"].waitForExistence(timeout: 5) {
            settings.tap()
        }
        XCTAssertTrue(app.textFields["node-name-field"].waitForExistence(timeout: 10))

        replace(app.textFields["node-name-field"], with: "mini1")
        replace(app.textFields["node-id-field"], with: "mini1")
        replace(app.textFields["frps-host-field"], with: "121.9.219.163")
        replace(app.textFields["frps-port-field"], with: "50193")
        replace(app.textFields["server-name-field"], with: "genome-mini1")
        replace(app.textFields["visitor-port-field"], with: "28080")
        XCTAssertTrue(app.secureTextFields["gateway-token-field"].exists)
        XCTAssertTrue(app.secureTextFields["frp-secret-field"].exists)
        XCTAssertTrue(app.secureTextFields["frps-token-field"].exists)

        let saveButton = app.buttons["save-node-button"]
        XCTAssertTrue(saveButton.isEnabled, "保存按钮不可用，输入未通过表单校验")
        saveButton.tap()
        Thread.sleep(forTimeInterval: 1)

        let synced = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", "STCP · 只读 · 已同步"))
            .firstMatch
        let connectionError = app.staticTexts["connection-error"]
        let settingsError = app.staticTexts["settings-error"]
        for _ in 0..<60 {
            if synced.exists || connectionError.exists || settingsError.exists { break }
            Thread.sleep(forTimeInterval: 1)
        }
        if settingsError.exists {
            XCTFail("节点配置失败：\(settingsError.label)")
            return
        }
        if connectionError.exists {
            XCTFail("真实节点连接失败：\(connectionError.label)")
            return
        }
        XCTAssertTrue(synced.exists, "真实节点未在 60 秒内完成同步")
    }

    @MainActor
    private func replace(_ field: XCUIElement, with text: String) {
        XCTAssertTrue(field.waitForExistence(timeout: 10), "输入框不存在")
        field.tap()
        let current = field.value as? String ?? ""
        let existing = current == field.placeholderValue ? "" : current
        if !existing.isEmpty {
            let deletes = String(repeating: XCUIKeyboardKey.delete.rawValue, count: existing.count + 1)
            field.typeText(deletes)
        }
        field.typeText(text)
        let actual = field.value as? String ?? ""
        let normalized = actual.replacingOccurrences(of: ",", with: "")
        XCTAssertEqual(normalized, text, "输入框 \(field.identifier) 的内容未正确提交")
    }

    private func required(_ name: String) throws -> String {
        guard let value = ProcessInfo.processInfo.environment[name], !value.isEmpty else {
            throw MissingEnvironmentVariable(name: name)
        }
        return value
    }
}
