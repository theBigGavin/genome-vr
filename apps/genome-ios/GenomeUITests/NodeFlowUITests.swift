import XCTest
import UIKit

private struct MissingEnvironmentVariable: Error, CustomStringConvertible {
    let name: String

    var description: String {
        "缺少 \(name) 环境变量，无法执行真实节点验收"
    }
}

private struct UnexpectedUIState: Error, CustomStringConvertible {
    let message: String

    var description: String { message }
}

final class NodeFlowUITests: XCTestCase {
    @MainActor
    func testConfigureAndConnectRealNode() throws {
        let app = try launchWithCredentials()

        let settings = app.buttons["节点设置"]
        if !app.textFields["node-name-field"].waitForExistence(timeout: 5) {
            settings.tap()
        }
        XCTAssertTrue(app.textFields["node-name-field"].waitForExistence(timeout: 10))
        configureSettings(app)
        try waitForSync(app)
    }

    @MainActor
    func testForegroundBackgroundRefresh() throws {
        let app = try launchAndSyncSavedNode()
        let previous = try lastUpdate(app)

        XCUIDevice.shared.press(.home)
        XCTAssertTrue(app.wait(for: .runningBackground, timeout: 10), "App 未进入后台")
        Thread.sleep(forTimeInterval: 3)
        app.activate()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 10), "App 未恢复前台")
        try waitForSync(app)
        try refreshAndWaitForUpdate(app, previous: previous)
    }

    @MainActor
    func testRefreshSavedRealNode() throws {
        let app = try launchAndSyncSavedNode()
        let previous = try lastUpdate(app)
        try refreshAndWaitForUpdate(app, previous: previous)
    }

    @MainActor
    func testSecondRealNodeAndSwitchBack() async throws {
        let app = try launchAndSyncSavedNode()
        app.terminate()
        app.launchEnvironment["GENOME_TEST_GATEWAY"] = try required("GENOME_TEST_LOCAL_GATEWAY")
        app.launchEnvironment["GENOME_TEST_FRPC_SECRET"] = try required("GENOME_TEST_LOCAL_FRPC_SECRET")
        app.launchEnvironment["GENOME_TEST_FRPS_TOKEN"] = try required("GENOME_TEST_FRPS_TOKEN")
        app.launch()
        try waitForSync(app)

        app.buttons["node-switcher"].tap()
        app.buttons["add-node-button"].tap()
        XCTAssertTrue(app.textFields["node-name-field"].waitForExistence(timeout: 10))
        replace(app.textFields["node-name-field"], with: "local-test")
        replace(app.textFields["node-id-field"], with: "local-test")
        replace(app.textFields["frps-host-field"], with: "121.9.219.163")
        replace(app.textFields["frps-port-field"], with: "50193")
        replace(app.textFields["server-name-field"], with: try required("GENOME_TEST_LOCAL_SERVER"))
        replace(app.textFields["visitor-port-field"], with: "28081")
        app.buttons["save-node-button"].tap()
        try waitForNode(app, name: "local-test", model: "local-test-model")

        app.buttons["show-command-button"].tap()
        let commandText = app.staticTexts["command-id"]
        XCTAssertTrue(commandText.waitForExistence(timeout: 10))
        let commandID = commandText.label.replacingOccurrences(of: "命令 ID：", with: "")
        XCTAssertFalse(commandID.isEmpty)
        let objective = "iOS directional command acceptance"
        let field = app.textViews["command-objective"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText(objective)
        app.buttons["submit-command-button"].tap()
        let result = app.staticTexts["command-result"]
        for _ in 0..<90 {
            if result.exists && result.label.contains("waiting_confirmation") { break }
            if app.staticTexts["command-message"].exists {
                throw UnexpectedUIState(message: app.staticTexts["command-message"].label)
            }
            Thread.sleep(forTimeInterval: 1)
        }
        XCTAssertTrue(result.exists && result.label.contains("waiting_confirmation"), "命令未进入待确认")

        let token = try required("GENOME_TEST_LOCAL_GATEWAY")
        let firstDuplicate = try await submitDirect(id: commandID, objective: objective, token: token)
        let secondDuplicate = try await submitDirect(id: commandID, objective: objective, token: token)
        XCTAssertNotNil(firstDuplicate)
        XCTAssertEqual(firstDuplicate, secondDuplicate)
        let proposal = try await currentProposal(token: token)
        let stale = try await decideProposalDirect(
            id: proposal.id, approved: true, contentHash: "sha256:wrong", token: token
        )
        XCTAssertEqual(stale, 409)
        let showProposals = app.buttons["show-proposals-button"]
        XCTAssertTrue(showProposals.waitForExistence(timeout: 30))
        showProposals.tap()
        let approveProposal = app.buttons["approve-proposal-\(proposal.id)"]
        XCTAssertTrue(approveProposal.waitForExistence(timeout: 10))
        approveProposal.tap()
        let proposalMessage = app.staticTexts["proposal-message"]
        XCTAssertTrue(proposalMessage.waitForExistence(timeout: 30))
        XCTAssertTrue(proposalMessage.label.contains("running"))
        app.buttons["close-proposals"].tap()

        print("GENOME_TEST_APPROVAL_READY")
        let pending = try await waitForApproval(token: token)
        let wrong = try await decideDirect(
            id: pending.id, approved: false, contentHash: "sha256:wrong", token: token
        )
        XCTAssertEqual(wrong, 409)
        app.buttons["show-approvals-button"].tap()
        let approve = app.buttons["approve-\(pending.id)"]
        XCTAssertTrue(approve.waitForExistence(timeout: 10), "审批页没有原请求")
        approve.tap()
        let approvalMessage = app.staticTexts["approval-message"]
        for _ in 0..<30 {
            if approvalMessage.exists && approvalMessage.label.contains("已批准") { break }
            Thread.sleep(forTimeInterval: 1)
        }
        XCTAssertTrue(approvalMessage.exists && approvalMessage.label.contains("已批准"))
        let repeated = try await decideDirect(
            id: pending.id, approved: false, contentHash: pending.contentHash, token: token
        )
        XCTAssertTrue(repeated == 404 || repeated == 409)
        app.buttons["close-approvals"].tap()
        let laneID = try await firstLaneID(token: token)
        let evidenceID = try await firstArtifactID(token: token, laneID: laneID)
        app.buttons["refresh-button"].tap()
        let lane = app.descendants(matching: .any)["lane-\(laneID)"]
        XCTAssertTrue(lane.waitForExistence(timeout: 30))
        lane.tap()
        let showArtifacts = app.buttons["show-artifacts-\(laneID)"]
        XCTAssertTrue(showArtifacts.waitForExistence(timeout: 10))
        showArtifacts.tap()
        let artifactName = app.staticTexts["artifact-name-\(evidenceID)"]
        XCTAssertTrue(artifactName.waitForExistence(timeout: 30))
        app.buttons["download-artifact-\(evidenceID)"].tap()
        let downloaded = app.staticTexts
            .matching(NSPredicate(format: "label BEGINSWITH %@", "已保存：remote-approval.txt"))
            .firstMatch
        XCTAssertTrue(downloaded.waitForExistence(timeout: 30), "真实产物未通过下载和本地哈希复核")
        app.buttons["close-artifacts"].tap()
        var finalStatus = ""
        for _ in 0..<30 {
            let command = try await getJSON(path: "/v1/commands/\(commandID)", token: token)
            finalStatus = command["status"] as? String ?? ""
            if finalStatus == "succeeded" { break }
            Thread.sleep(forTimeInterval: 1)
        }
        XCTAssertEqual(finalStatus, "succeeded", "原命令未从提案确认推进到最终成功")

        app.buttons["open-lane-\(laneID)"].tap()
        XCTAssertTrue(app.staticTexts["lane-detail-title"].waitForExistence(timeout: 30))
        let timeline = try await getJSON(path: "/v1/lanes/\(laneID)/events?limit=100", token: token)
        XCTAssertFalse((timeline["items"] as? [[String: Any]])?.isEmpty ?? true)
        let followUp = app.textViews["follow-up-input"]
        XCTAssertTrue(followUp.waitForExistence(timeout: 10))
        replace(followUp, with: "请补充一段结果说明，不再修改文件")
        app.buttons["send-follow-up"].tap()
        let followUpCommand = app.staticTexts["follow-up-command-id"]
        XCTAssertTrue(followUpCommand.waitForExistence(timeout: 30))
        let followUpID = followUpCommand.label
        let pendingFollowUp = try await getJSON(path: "/v1/commands/\(followUpID)", token: token)
        XCTAssertEqual(pendingFollowUp["status"] as? String, "waiting_confirmation")
        app.buttons["close-lane-detail"].tap()
        let showFollowUpProposal = app.buttons["show-proposals-button"]
        XCTAssertTrue(showFollowUpProposal.waitForExistence(timeout: 30))
        let proposalList = try await getJSON(path: "/v1/proposals", token: token)
        let followUpProposal = (proposalList["items"] as? [[String: Any]])?.first
        XCTAssertEqual(followUpProposal?["action"] as? String, "continue_lane")
        XCTAssertTrue((followUpProposal?["execution_input"] as? String)?.contains("不再修改文件") == true)
        showFollowUpProposal.tap()
        let followUpPending = try await currentProposal(token: token)
        let approveFollowUp = app.buttons["approve-proposal-\(followUpPending.id)"]
        XCTAssertTrue(approveFollowUp.waitForExistence(timeout: 10))
        approveFollowUp.tap()
        XCTAssertTrue(app.staticTexts["proposal-message"].waitForExistence(timeout: 30))
        app.buttons["close-proposals"].tap()
        var followUpStatus = ""
        for _ in 0..<30 {
            let command = try await getJSON(path: "/v1/commands/\(followUpID)", token: token)
            followUpStatus = command["status"] as? String ?? ""
            if followUpStatus == "succeeded" { break }
            Thread.sleep(forTimeInterval: 1)
        }
        XCTAssertEqual(followUpStatus, "succeeded", "补充要求未在原 Lane 完成")

        app.buttons["node-switcher"].tap()
        app.buttons["select-node-mini1"].tap()
        try waitForNode(app, name: "mini1", model: "qwen3.8-flash-next-iq3_s")
    }

    @MainActor
    private func waitForNode(_ app: XCUIApplication, name: String, model: String) throws {
        try waitForSync(app)
        for _ in 0..<60 {
            let nameExists = app.descendants(matching: .any)
                .matching(NSPredicate(format: "label CONTAINS %@", name))
                .firstMatch.exists
            let modelExists = app.staticTexts
                .matching(NSPredicate(format: "label CONTAINS %@", model))
                .firstMatch.exists
            if nameExists && modelExists { return }
            if app.staticTexts["connection-error"].exists {
                throw UnexpectedUIState(
                    message: "节点 \(name) 连接失败：\(app.staticTexts["connection-error"].label)"
                )
            }
            Thread.sleep(forTimeInterval: 1)
        }
        throw UnexpectedUIState(message: "未看到节点 \(name) 的真实模型标识")
    }

    @MainActor
    private func launchWithCredentials() throws -> XCUIApplication {
        let app = XCUIApplication()
        for name in ["GENOME_TEST_GATEWAY", "GENOME_TEST_FRPC_SECRET", "GENOME_TEST_FRPS_TOKEN"] {
            app.launchEnvironment[name] = try required(name)
        }
        app.launch()
        return app
    }

    @MainActor
    private func launchAndSyncSavedNode() throws -> XCUIApplication {
        let app = try launchWithCredentials()
        if app.textFields["node-name-field"].waitForExistence(timeout: 5) {
            configureSettings(app)
        } else {
            XCTAssertTrue(app.buttons["refresh-button"].waitForExistence(timeout: 10))
            let currentMini = app.descendants(matching: .any)
                .matching(NSPredicate(format: "label CONTAINS %@", "mini1"))
                .firstMatch
            if !currentMini.exists {
                app.buttons["node-switcher"].tap()
                let selectMini = app.buttons["select-node-mini1"]
                if selectMini.waitForExistence(timeout: 5) {
                    selectMini.tap()
                } else {
                    app.buttons["settings-button"].tap()
                    configureSettings(app)
                }
            }
        }
        do {
            try waitForSync(app)
        } catch let error as UnexpectedUIState {
            guard error.message.contains("凭据") else { throw error }
            // Keychain 可跨卸载保留；必须用当前设备凭据显式恢复，而不是假装卸载已清理。
            app.buttons["settings-button"].tap()
            configureSettings(app)
            try waitForSync(app)
        }
        return app
    }

    @MainActor
    private func configureSettings(_ app: XCUIApplication) {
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
    }

    @MainActor
    private func waitForSync(_ app: XCUIApplication) throws {
        let synced = syncedElement(app)
        let connectionError = app.staticTexts["connection-error"]
        let settingsError = app.staticTexts["settings-error"]
        for _ in 0..<60 {
            if synced.exists || connectionError.exists || settingsError.exists { break }
            Thread.sleep(forTimeInterval: 1)
        }
        if settingsError.exists {
            throw UnexpectedUIState(message: "节点配置失败：\(settingsError.label)")
        }
        if connectionError.exists {
            throw UnexpectedUIState(message: "真实节点连接失败：\(connectionError.label)")
        }
        guard synced.exists else {
            throw UnexpectedUIState(message: "真实节点未在 60 秒内完成同步")
        }
    }

    @MainActor
    private func lastUpdate(_ app: XCUIApplication) throws -> String {
        let updated = app.staticTexts
            .matching(NSPredicate(format: "label BEGINSWITH %@", "更新于 "))
            .firstMatch
        guard updated.waitForExistence(timeout: 10) else {
            throw UnexpectedUIState(message: "没有真实节点更新时间")
        }
        return updated.label
    }

    @MainActor
    private func refreshAndWaitForUpdate(_ app: XCUIApplication, previous: String) throws {
        Thread.sleep(forTimeInterval: 1.1)
        let refresh = app.buttons["refresh-button"]
        XCTAssertTrue(refresh.isEnabled, "刷新按钮不可用")
        refresh.tap()

        let updated = app.staticTexts
            .matching(NSPredicate(format: "label BEGINSWITH %@", "更新于 "))
            .firstMatch
        for _ in 0..<60 {
            if updated.exists && updated.label != previous && syncedElement(app).exists { return }
            if app.staticTexts["connection-error"].exists {
                throw UnexpectedUIState(
                    message: "刷新失败：\(app.staticTexts["connection-error"].label)"
                )
            }
            Thread.sleep(forTimeInterval: 1)
        }
        throw UnexpectedUIState(message: "刷新后更新时间未变化：\(previous)")
    }

    @MainActor
    private func syncedElement(_ app: XCUIApplication) -> XCUIElement {
        app.descendants(matching: .any)
            .matching(NSPredicate(
                format: "label CONTAINS %@ AND label CONTAINS %@",
                "STCP ·", "已同步"
            ))
            .firstMatch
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
        UIPasteboard.general.string = text
        field.typeKey("v", modifierFlags: .command)
        Thread.sleep(forTimeInterval: 0.2)
        UIPasteboard.general.string = ""
        let actual = field.value as? String ?? ""
        let normalized = actual.replacingOccurrences(of: ",", with: "")
        XCTAssertEqual(normalized, text, "输入框 \(field.identifier) 的内容未正确提交")
    }

    private func firstLaneID(token: String) async throws -> String {
        let body = try await getJSON(path: "/v1/lanes?limit=100", token: token)
        XCTAssertEqual(body["has_more"] as? Bool, false)
        guard let lane = (body["items"] as? [[String: Any]])?.first,
              let id = lane["id"] as? String else {
            throw UnexpectedUIState(message: "真实执行没有产生 Lane")
        }
        return id
    }

    private func firstArtifactID(token: String, laneID: String) async throws -> String {
        let work = try await getJSON(path: "/v1/lanes/\(laneID)/work-items?limit=100", token: token)
        XCTAssertEqual(work["has_more"] as? Bool, false)
        for item in work["items"] as? [[String: Any]] ?? [] {
            guard let workID = item["id"] as? String else { continue }
            let evidence = try await getJSON(path: "/v1/work-items/\(workID)/evidence?limit=100", token: token)
            XCTAssertEqual(evidence["has_more"] as? Bool, false)
            if let record = (evidence["items"] as? [[String: Any]])?.first(where: {
                $0["kind"] as? String == "acceptance_success" &&
                    $0["artifact_location"] as? String == "remote-approval.txt"
            }), let id = record["id"] as? String {
                return id
            }
        }
        throw UnexpectedUIState(message: "真实验收没有产生 remote-approval.txt 的 acceptance_success Evidence")
    }

    private func getJSON(path: String, token: String) async throws -> [String: Any] {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:28081\(path)")!)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
        let (data, response) = try await URLSession(configuration: .ephemeral).data(for: request)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        return try JSONSerialization.jsonObject(with: data) as? [String: Any] ?? [:]
    }

    private func currentProposal(token: String) async throws -> (id: String, contentHash: String) {
        let body = try await getJSON(path: "/v1/proposals", token: token)
        guard let proposal = (body["items"] as? [[String: Any]])?.first,
              let id = proposal["id"] as? String,
              let hash = proposal["content_hash"] as? String else {
            throw UnexpectedUIState(message: "没有真实的待确认提案")
        }
        return (id, hash)
    }

    private func decideProposalDirect(id: String, approved: Bool, contentHash: String, token: String) async throws -> Int {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:28081/v1/proposals/\(id)")!)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "approved": approved,
            "content_hash": contentHash,
        ])
        let (_, response) = try await URLSession(configuration: .ephemeral).data(for: request)
        return (response as? HTTPURLResponse)?.statusCode ?? 0
    }

    private func waitForApproval(token: String) async throws -> (id: String, contentHash: String) {
        for _ in 0..<90 {
            var request = URLRequest(url: URL(string: "http://127.0.0.1:28081/v1/approvals")!)
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
            request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
            let (data, response) = try await URLSession(configuration: .ephemeral).data(for: request)
            if (response as? HTTPURLResponse)?.statusCode == 200 {
                let body = try JSONSerialization.jsonObject(with: data) as? [String: Any]
                if let first = (body?["items"] as? [[String: Any]])?.first,
                   let id = first["id"] as? String,
                   let hash = first["content_hash"] as? String {
                    XCTAssertTrue((first["detail"] as? String)?.contains("remote-approval.txt") == true)
                    return (id, hash)
                }
            }
            Thread.sleep(forTimeInterval: 1)
        }
        throw UnexpectedUIState(message: "节点未产生真实工具审批")
    }

    private func decideDirect(id: String, approved: Bool, contentHash: String, token: String) async throws -> Int {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:28081/v1/approvals/\(id)")!)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "approved": approved,
            "content_hash": contentHash,
        ])
        let (_, response) = try await URLSession(configuration: .ephemeral).data(for: request)
        return (response as? HTTPURLResponse)?.statusCode ?? 0
    }

    private func submitDirect(id: String, objective: String, token: String) async throws -> String? {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:28081/v1/commands")!)
        request.httpMethod = "POST"
        request.timeoutInterval = 60
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: ["command_id": id, "objective": objective])
        let (data, response) = try await URLSession(configuration: .ephemeral).data(for: request)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        let body = try JSONSerialization.jsonObject(with: data) as? [String: Any]
        return body?["proposal_id"] as? String
    }

    private func required(_ name: String) throws -> String {
        guard let value = ProcessInfo.processInfo.environment[name], !value.isEmpty else {
            throw MissingEnvironmentVariable(name: name)
        }
        return value
    }
}
