package com.thebiggavin.genome

import androidx.test.platform.app.InstrumentationRegistry
import java.io.IOException
import java.util.Collections
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FollowUpDraftTest {
    @Test
    fun failedSubmissionSurvivesReopenAndRetriesWithTheSameID() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val profiles = ProfileStore(context)
        val original = profiles.load()
        val profile = NodeProfile(
            id = "follow-up-draft-test",
            name = "draft-test",
            frpsHost = "127.0.0.1",
            frpsPort = 7000,
            serverName = "follow-up-draft-test",
            visitorPort = 28999,
        )
        val lane = LaneSummary(
            id = "draft-lane",
            objective = "验证断网恢复",
            updatedAt = "2026-12-17T00:00:00Z",
            latestWorkStatus = "succeeded",
        )
        val client = FollowUpClient(lane)
        val drafts = CommandDraftStore(context)
        val key = followUpDraftKey(profile.id, lane.id)
        val credentials = CredentialStore(context)
        credentials.set("test-gateway", CredentialStore.gatewayAccount(profile.id))
        credentials.set("test-frp", CredentialStore.frpAccount(profile.id))
        profiles.save(NodeRegistry(listOf(profile), profile.id))
        try {
            val model = AppViewModel(
                profiles,
                credentials,
                NoopVisitor,
                drafts,
                context.filesDir,
                client,
            )
            model.load()
            waitUntil { model.state.laneEventSupport && model.state.laneContinueSupport }
            model.showTaskDetail(lane)
            model.updateFollowUp("网络失败后的补充要求")
            model.sendFollowUp()
            waitUntil { model.state.lastFollowUpCommandID != null && !model.state.isSendingFollowUp }
            val commandID = model.state.lastFollowUpCommandID
            assertNotNull(commandID)
            assertEquals("网络失败后的补充要求", model.state.followUpDraft)
            assertTrue(model.state.laneDetailMessage?.contains("沿用原命令 ID") == true)
            assertEquals(commandID, drafts.load(key)?.id)

            model.dismissTaskDetail()
            model.showTaskDetail(lane)
            assertEquals("网络失败后的补充要求", model.state.followUpDraft)
            assertEquals(commandID, model.state.lastFollowUpCommandID)
            model.sendFollowUp()
            waitUntil { model.state.followUpDraft.isEmpty() && !model.state.isSendingFollowUp }
            assertEquals(listOf(commandID, commandID), client.commandIDs)
            assertNull(drafts.load(key))
            assertTrue(model.state.laneDetailMessage?.contains("新提案") == true)
        } finally {
            drafts.clear(key)
            profiles.save(original)
        }
    }

    private fun waitUntil(condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 10_000
        while (!condition()) {
            assertTrue("等待 ViewModel 状态超时", System.currentTimeMillis() < deadline)
            Thread.sleep(20)
        }
    }
}

private object NoopVisitor : FrpVisitor {
    override suspend fun start(profile: NodeProfile, secret: String, frpsToken: String?): String =
        "http://127.0.0.1:1"

    override suspend fun stop() = Unit
}

private class FollowUpClient(private val lane: LaneSummary) : NodeClient {
    private val failNext = AtomicBoolean(true)
    val commandIDs: MutableList<String> = Collections.synchronizedList(mutableListOf())

    override suspend fun capabilities() = NodeCapabilities(
        commandSubmission = true,
        capabilities = listOf("lane_events", "lane_continue"),
    )

    override suspend fun status() = NodeStatus(
        version = "test",
        model = "test",
        session = "default",
        lanes = 1,
        backgroundActive = 0,
        pendingProposals = 0,
        pendingApprovalCount = 0,
        toolCount = 0,
    )

    override suspend fun allLanes(): List<LaneSummary> = listOf(lane)

    override suspend fun sessionEvents(id: String, after: ULong?, limit: Int): EventPage<SessionEventSummary> =
        EventPage(emptyList(), null, false)

    override suspend fun laneEvents(id: String, after: ULong?, limit: Int): EventPage<SessionEventSummary> =
        EventPage(emptyList(), null, false)

    override suspend fun submitCommand(id: String, objective: String): NodeCommand =
        throw IOException("本测试只验证原 Lane 追问")

    override suspend fun continueLane(id: String, laneID: String, objective: String): NodeCommand {
        commandIDs += id
        if (failNext.getAndSet(false)) throw IOException("模拟第一次网络失败")
        return NodeCommand(
            id = id,
            status = "waiting_confirmation",
            message = "等待确认",
            laneID = laneID,
            proposalID = "proposal-after-retry",
        )
    }

    override suspend fun commandStatus(id: String): NodeCommand =
        throw IOException("本测试不需要状态查询")

    override suspend fun approvals(): List<NodeApproval> = emptyList()

    override suspend fun resolveApproval(id: String, approved: Boolean, contentHash: String): NodeApprovalDecision =
        throw IOException("本测试不需要审批")

    override suspend fun proposals(): List<NodeProposal> = emptyList()

    override suspend fun resolveProposal(id: String, approved: Boolean, contentHash: String): NodeProposalDecision =
        throw IOException("本测试不需要提案裁决")

    override suspend fun artifacts(laneID: String): List<EvidenceSummary> = emptyList()

    override suspend fun artifact(id: String): NodeArtifact =
        throw IOException("本测试不需要产物")
}
