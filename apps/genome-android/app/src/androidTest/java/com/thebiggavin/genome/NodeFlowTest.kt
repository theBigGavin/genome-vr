package com.thebiggavin.genome

import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.printToLog
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class NodeFlowTest {
    @get:Rule
    val compose = createAndroidComposeRule<MainActivity>()

    @Test
    fun timestampFormattingWorksOnAndroidRuntime() {
        org.junit.Assert.assertEquals(
            "12-11 16:29",
            LanePresentation.timestamp(
                "2026-12-11T08:29:40.423565+00:00",
                java.time.ZoneId.of("Asia/Shanghai"),
            ),
        )
    }

    @Test
    fun configuresRealNodeAndReadsStatus() {
        configureMini1IfNeeded()
        waitForNode("mini1", null)
    }

    @Test
    fun registersSecondRealNodeAndSwitchesBothWays() {
        configureMini1IfNeeded()
        waitForNode("mini1", null)
        val args = InstrumentationRegistry.getArguments()
        val localGateway = args.getString("localGateway")
        val localSecret = args.getString("localFrpSecret")
        val localServer = args.getString("localServerName")
        assertNotNull(localGateway)
        assertNotNull(localSecret)
        assertNotNull(localServer)

        compose.onNodeWithTag("node-switcher").performClick()
        compose.onNodeWithTag("add-node-button").performClick()
        fill("node-name-field", "local-test")
        fill("node-id-field", "local-test")
        fill("frps-host-field", "121.9.219.163")
        fill("frps-port-field", "50193")
        fill("server-name-field", localServer!!)
        fill("visitor-port-field", "28081")
        fill("gateway-token-field", localGateway!!)
        fill("frp-secret-field", localSecret!!)
        compose.onNodeWithTag("frps-token-field").performScrollTo()
        fill("frps-token-field", args.getString("frpsToken")!!)
        compose.onNodeWithTag("save-node-button").performClick()
        waitForNode("local-test", "local-test-model")

        compose.onNodeWithTag("show-command-button").performClick()
        compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("command-id").fetchSemanticsNodes().isNotEmpty()
        }
        val commandText = compose.onNodeWithTag("command-id").fetchSemanticsNode().config
            .get(SemanticsProperties.Text).joinToString("") { it.text }
        val commandID = commandText.substringAfter("命令 ID：")
        assertTrue(commandID.isNotBlank())
        val objective = "Android directional command acceptance"
        fill("command-objective", objective)
        compose.onNodeWithTag("submit-command-button").performClick()
        compose.waitUntil(90_000) {
            compose.onAllNodesWithTag("command-result").fetchSemanticsNodes().isNotEmpty() &&
                compose.onAllNodesWithText("waiting_confirmation", substring = true)
                    .fetchSemanticsNodes().isNotEmpty()
        }
        val client = HttpNodeClient("http://127.0.0.1:28081", localGateway)
        val firstDuplicate = kotlinx.coroutines.runBlocking { client.submitCommand(commandID, objective) }
        val secondDuplicate = kotlinx.coroutines.runBlocking { client.submitCommand(commandID, objective) }
        assertTrue(firstDuplicate.proposalID != null)
        org.junit.Assert.assertEquals(firstDuplicate.proposalID, secondDuplicate.proposalID)
        val proposal = kotlinx.coroutines.runBlocking { client.proposals().single() }
        val stale = kotlinx.coroutines.runBlocking {
            runCatching { client.resolveProposal(proposal.id, true, "sha256:wrong") }.exceptionOrNull()
        }
        assertNotNull(stale)
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("show-proposals-button").fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("show-proposals-button").performClick()
        compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("approve-proposal-${proposal.id}").fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("approve-proposal-${proposal.id}").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithText("running", substring = true).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("close-proposals").performClick()

        println("GENOME_TEST_APPROVAL_READY")
        var pending: NodeApproval? = null
        compose.waitUntil(90_000) {
            pending = kotlinx.coroutines.runBlocking {
                runCatching { client.approvals() }.getOrNull()?.firstOrNull()
            }
            pending != null
        }
        val approval = pending!!
        assertTrue(approval.detail.contains("remote-approval.txt"))
        val wrong = kotlinx.coroutines.runBlocking {
            runCatching { client.resolveApproval(approval.id, false, "sha256:wrong") }.exceptionOrNull()
        }
        assertNotNull(wrong)
        compose.onNodeWithTag("show-approvals-button").performClick()
        compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("approve-${approval.id}").fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("approve-${approval.id}").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("approval-message").fetchSemanticsNodes().isNotEmpty()
        }
        val repeated = kotlinx.coroutines.runBlocking {
            runCatching { client.resolveApproval(approval.id, false, approval.contentHash) }.exceptionOrNull()
        }
        assertNotNull(repeated)
        compose.onNodeWithTag("close-approvals").performClick()
        val lane = kotlinx.coroutines.runBlocking { client.allLanes().single() }
        val evidence = kotlinx.coroutines.runBlocking { client.artifacts(lane.id).single() }
        org.junit.Assert.assertEquals("remote-approval.txt", evidence.artifactLocation)
        var laneShown = false
        for (attempt in 1..3) {
            compose.onNodeWithTag("refresh-button").performClick()
            try {
                compose.waitUntil(15_000) {
                    compose.onAllNodesWithTag("lane-${lane.id}").fetchSemanticsNodes().isNotEmpty()
                }
                laneShown = true
            } catch (error: Throwable) {
                compose.onRoot(useUnmergedTree = true).printToLog("GENOME_ARTIFACT_FAILURE_$attempt")
            }
            if (laneShown) break
        }
        assertTrue("Lane 未在限定刷新次数内显示", laneShown)
        compose.onNodeWithTag("lane-${lane.id}").performClick()
        compose.onNodeWithTag("show-artifacts-${lane.id}").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("artifact-name-${evidence.id}", useUnmergedTree = true)
                .fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("download-artifact-${evidence.id}").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("artifact-message-${evidence.id}").fetchSemanticsNodes().isNotEmpty()
        }
        val saved = java.io.File(
            InstrumentationRegistry.getInstrumentation().targetContext.filesDir,
            "Genome/local-test/remote-approval.txt",
        )
        assertTrue(saved.isFile)
        org.junit.Assert.assertEquals("approved by real tool flow\n", saved.readText())
        compose.onNodeWithTag("close-artifacts").performClick()
        compose.waitUntil(30_000) {
            kotlinx.coroutines.runBlocking {
                runCatching { client.commandStatus(commandID).status == "succeeded" }.getOrDefault(false)
            }
        }

        compose.onNodeWithTag("open-lane-${lane.id}").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("lane-detail-title").fetchSemanticsNodes().isNotEmpty()
        }
        val timeline = kotlinx.coroutines.runBlocking { client.laneEvents(lane.id, null, 100) }
        assertTrue(timeline.items.isNotEmpty())
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("lane-event-${timeline.items.first().seq}").fetchSemanticsNodes().isNotEmpty()
        }
        fill("follow-up-input", "请补充一段结果说明，不再修改文件")
        compose.onNodeWithTag("send-follow-up").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("follow-up-command-id").fetchSemanticsNodes().isNotEmpty()
        }
        val followUpID = compose.onNodeWithTag("follow-up-command-id").fetchSemanticsNode().config
            .get(SemanticsProperties.Text).joinToString("") { it.text }
        assertTrue(followUpID.isNotBlank())
        assertTrue(kotlinx.coroutines.runBlocking { client.commandStatus(followUpID).status } == "waiting_confirmation")
        val followUpText = "请补充一段结果说明，不再修改文件"
        val duplicateFollowUp = kotlinx.coroutines.runBlocking {
            client.continueLane(followUpID, lane.id, followUpText)
        }
        org.junit.Assert.assertEquals(followUpID, duplicateFollowUp.id)
        assertTrue(duplicateFollowUp.proposalID != null)
        val wrongLane = kotlinx.coroutines.runBlocking {
            runCatching { client.continueLane(followUpID, "another-lane", followUpText) }.exceptionOrNull()
        }
        assertNotNull(wrongLane)
        compose.onNodeWithTag("close-lane-detail").performClick()
        compose.onNodeWithTag("main-content").performScrollToNode(hasTestTag("show-proposals-button"))
        val followUpProposal = kotlinx.coroutines.runBlocking { client.proposals().single() }
        org.junit.Assert.assertEquals("continue_lane", followUpProposal.action)
        assertTrue(followUpProposal.executionInput.contains("不再修改文件"))
        compose.onNodeWithTag("show-proposals-button").performClick()
        compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("approve-proposal-${followUpProposal.id}").fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("approve-proposal-${followUpProposal.id}").performClick()
        compose.waitUntil(30_000) {
            compose.onAllNodesWithTag("proposal-message").fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("close-proposals").performClick()
        compose.waitUntil(30_000) {
            kotlinx.coroutines.runBlocking {
                runCatching { client.commandStatus(followUpID).status == "succeeded" }.getOrDefault(false)
            }
        }

        compose.onNodeWithTag("node-switcher").performClick()
        compose.onNodeWithTag("select-node-mini1").performClick()
        waitForNode("mini1", "qwen3.8-flash-next-iq3_s")
    }

    private fun configureMini1IfNeeded() {
        if (compose.onAllNodesWithTag("node-name-field").fetchSemanticsNodes().isEmpty()) {
            compose.onNodeWithTag("settings-button").performClick()
        }
        compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("node-name-field").fetchSemanticsNodes().isNotEmpty()
        }
        val args = InstrumentationRegistry.getArguments()
        val gateway = args.getString("gateway")
        val frpSecret = args.getString("frpSecret")
        val frpsToken = args.getString("frpsToken")
        assertNotNull(gateway)
        assertNotNull(frpSecret)
        assertNotNull(frpsToken)
        fill("node-name-field", "mini1")
        fill("node-id-field", "mini1")
        fill("frps-host-field", "121.9.219.163")
        fill("frps-port-field", "50193")
        fill("server-name-field", "genome-mini1")
        fill("visitor-port-field", "28080")
        fill("gateway-token-field", gateway!!)
        fill("frp-secret-field", frpSecret!!)
        compose.onNodeWithTag("frps-token-field").performScrollTo()
        fill("frps-token-field", frpsToken!!)
        compose.onNodeWithTag("save-node-button").performClick()
    }

    private fun waitForNode(name: String, model: String?) {
        compose.waitUntil(90_000) {
            compose.onAllNodesWithText(name, substring = false).fetchSemanticsNodes().isNotEmpty() &&
                compose.onAllNodesWithText("已同步", substring = true)
                    .fetchSemanticsNodes().isNotEmpty()
        }
        if (model != null) {
            compose.onNodeWithTag("main-content").performScrollToNode(hasTestTag("node-status"))
            compose.waitUntil(30_000) {
                compose.onAllNodesWithText(model, substring = true).fetchSemanticsNodes().isNotEmpty()
            }
            compose.onNodeWithTag("main-content").performScrollToNode(hasTestTag("connection-header"))
        }
    }

    private fun fill(tag: String, value: String) {
        compose.onNodeWithTag(tag).performTextClearance()
        compose.onNodeWithTag(tag).performTextInput(value)
    }
}
