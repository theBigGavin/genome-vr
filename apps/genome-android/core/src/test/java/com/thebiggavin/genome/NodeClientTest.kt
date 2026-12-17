package com.thebiggavin.genome

import kotlinx.coroutines.runBlocking
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class NodeClientTest {
    @Test
    fun httpClientDecodesRealModelsAndPaginates() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"version":"0.10.3","model":"test","session":"default","lanes":3,"background_active":1,"pending_proposals":0,"pending_approval_count":0,"tool_count":8}"""))
        server.enqueue(json("""{"items":[{"id":"lane-1","objective":"第一项","summary":null,"updated_at":"2026-12-15T00:00:00Z","latest_work_status":"succeeded"},{"id":"lane-2","objective":"第二项","summary":null,"updated_at":"2026-12-15T00:00:01Z","latest_work_status":"running"}],"next_cursor":"next","has_more":true}"""))
        server.enqueue(json("""{"items":[{"id":"lane-3","objective":"第三项","summary":null,"updated_at":"2026-12-15T00:00:02Z","latest_work_status":"pending"}],"next_cursor":null,"has_more":false}"""))
        server.enqueue(json("""{"items":[{"seq":2,"recorded_at":null,"role":"assistant","content_chars":4,"content_preview":"完成","tool_call_count":0}],"next_cursor":2,"has_more":false}"""))
        server.start()
        try {
            val client = HttpNodeClient(server.url("/").toString(), "synthetic-token", OkHttpClient())
            assertEquals(1, client.status().backgroundActive)
            assertEquals(listOf("lane-1", "lane-2", "lane-3"), client.allLanes().map { it.id })
            assertEquals(2UL, client.sessionEvents("default", 1UL, 50).items.first().seq)
            repeat(4) {
                val request = server.takeRequest()
                assertEquals("Bearer synthetic-token", request.getHeader("Authorization"))
                assertEquals("1", request.getHeader("X-Genome-Protocol"))
            }
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun highPrecisionCursorRemainsOpaqueAcrossPages() = runBlocking {
        val server = MockWebServer()
        val cursor = "2026-12-15T10:34:10.123456789Z:lane-1"
        server.enqueue(json("""{"items":[{"id":"lane-1","objective":"A","updated_at":"2026-12-15T10:34:10.123456789Z"}],"next_cursor":"$cursor","has_more":true}"""))
        server.enqueue(json("""{"items":[],"next_cursor":null,"has_more":false}"""))
        server.start()
        try {
            HttpNodeClient(server.url("/").toString(), "token", OkHttpClient()).allLanes()
            server.takeRequest()
            assertEquals(cursor, server.takeRequest().requestUrl?.queryParameter("cursor"))
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun duplicateLaneIsRejected() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"items":[{"id":"same","objective":"A","updated_at":"now"},{"id":"same","objective":"B","updated_at":"now"}],"has_more":false}"""))
        server.start()
        try {
            val error = runCatching {
                HttpNodeClient(server.url("/").toString(), "token", OkHttpClient()).allLanes()
            }.exceptionOrNull()
            assertTrue(error is IllegalArgumentException)
            assertTrue(error?.message?.contains("重复记录") == true)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun profileValidationMatchesBothPlatforms() {
        val profile = NodeProfile.initial.copy(frpsHost = "frps.test")
        ProfileValidation.validate(profile)
        for (invalid in listOf(
            profile.copy(id = ""),
            profile.copy(frpsHost = ""),
            profile.copy(frpsPort = 0),
            profile.copy(visitorPort = 65536),
        )) {
            try {
                ProfileValidation.validate(invalid)
                fail("非法配置不应通过：$invalid")
            } catch (_: IllegalArgumentException) {
                // 预期拒绝。
            }
        }
    }

    @Test
    fun oversizedResponseFailsInsteadOfLeavingRequestSuspended() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"version":"${"x".repeat(1_048_577)}"}"""))
        server.start()
        try {
            val error = runCatching {
                kotlinx.coroutines.withTimeout(5_000) {
                    HttpNodeClient(server.url("/").toString(), "token", OkHttpClient()).status()
                }
            }.exceptionOrNull()
            assertTrue(error is IllegalArgumentException)
            assertTrue(error?.message?.contains("1 MiB") == true)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun missingCommandCapabilityRemainsReadOnly() {
        val capabilities = GenomeJson.decodeFromString(NodeCapabilities.serializer(), "{}")
        assertTrue(!capabilities.commandSubmission)
        assertTrue(!capabilities.remoteApproval)
        assertTrue(!capabilities.laneEventSupport)
        assertTrue(!capabilities.laneContinueSupport)
    }

    @Test
    fun laneCapabilitiesAreExplicitAndSubmissionAloneIsInsufficient() {
        val capabilities = GenomeJson.decodeFromString(
            NodeCapabilities.serializer(),
            """{"command_submission":true,"capabilities":["lane_events","lane_continue"]}""",
        )
        assertTrue(capabilities.laneEventSupport)
        assertTrue(capabilities.laneContinueSupport)
        val submissionOnly = GenomeJson.decodeFromString(
            NodeCapabilities.serializer(), """{"command_submission":true}""",
        )
        assertTrue(!submissionOnly.laneEventSupport)
        assertTrue(!submissionOnly.laneContinueSupport)
    }

    @Test
    fun followUpDraftReusesIdOnlyForTheSameLaneAndObjective() {
        val original = followUpCommandDraft(null, "node-1", "lane-1", "补充说明", "command-1")
        assertEquals("command-1", original.id)
        assertEquals("follow-up:node-1:lane-1", original.nodeID)
        assertEquals(
            "command-1",
            followUpCommandDraft(original, "node-1", "lane-1", "补充说明", "command-2").id,
        )
        assertEquals(
            "command-3",
            followUpCommandDraft(original, "node-1", "lane-1", "修改后的说明", "command-3").id,
        )
        assertEquals(
            "command-4",
            followUpCommandDraft(original, "node-1", "lane-2", "补充说明", "command-4").id,
        )
    }

    @Test
    fun commandSubmissionUsesStableIdAndReturnsOriginalProposal() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"command_submission":true}"""))
        val command = """{"id":"command-1","status":"waiting_confirmation","message":"提案等待确认","proposal_id":"proposal-1"}"""
        server.enqueue(json(command))
        server.enqueue(json(command))
        server.enqueue(json(command))
        server.start()
        try {
            val client = HttpNodeClient(
                server.url("/").toString(), "synthetic-token", OkHttpClient(), OkHttpClient(),
            )
            assertTrue(client.capabilities().commandSubmission)
            val first = client.submitCommand("command-1", "测试任务")
            val duplicate = client.submitCommand("command-1", "测试任务")
            assertEquals("proposal-1", first.proposalID)
            assertEquals(first, duplicate)
            assertEquals(first, client.commandStatus("command-1"))
            assertEquals("GET", server.takeRequest().method)
            repeat(2) {
                val request = server.takeRequest()
                assertEquals("POST", request.method)
                assertTrue(request.body.readUtf8().contains("command-1"))
            }
            assertEquals("GET", server.takeRequest().method)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun remoteApprovalPreservesContentHashAndDecision() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"command_submission":false,"remote_approval":true}"""))
        server.enqueue(json("""{"items":[{"id":"approval-1","kind":"write","detail":"原变更","content_hash":"sha256:abc"}]}"""))
        server.enqueue(json("""{"id":"approval-1","approved":true}"""))
        server.start()
        try {
            val client = HttpNodeClient(
                server.url("/").toString(), "synthetic-token", OkHttpClient(), OkHttpClient(),
            )
            assertTrue(client.capabilities().remoteApproval)
            assertEquals("sha256:abc", client.approvals().first().contentHash)
            assertTrue(client.resolveApproval("approval-1", true, "sha256:abc").approved)
            assertEquals("GET", server.takeRequest().method)
            assertEquals("GET", server.takeRequest().method)
            val decision = server.takeRequest()
            assertEquals("POST", decision.method)
            val body = decision.body.readUtf8()
            assertTrue(body.contains("sha256:abc"))
            assertTrue(body.contains("\"approved\":true"))
        } finally {
            server.shutdown()
        }
    }

    private fun json(body: String) = MockResponse()
        .setHeader("Content-Type", "application/json")
        .setBody(body)
}
