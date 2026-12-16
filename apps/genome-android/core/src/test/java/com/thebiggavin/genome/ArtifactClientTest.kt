package com.thebiggavin.genome

import java.nio.file.Files
import kotlinx.coroutines.runBlocking
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class ArtifactClientTest {
    @Test
    fun artifactPagesAreCompleteAndDownloadIsDecoded() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"items":[{"id":"item-1"}],"next_cursor":"next","has_more":true}"""))
        server.enqueue(json("""{"items":[{"id":"item-2"}],"next_cursor":null,"has_more":false}"""))
        server.enqueue(json("""{"items":[{"id":"evidence-1","work_item_id":"item-1","kind":"acceptance_success","artifact_location":"remote-approval.txt","content_hash":"sha256:7af227b174cc44f1c369b575e2b77cac4744611cd2e2bf123ce63643fee0741b","description":"真实文件","created_at":"now"}],"has_more":false}"""))
        server.enqueue(json("""{"items":[],"next_cursor":null,"has_more":false}"""))
        server.enqueue(json("""{"id":"evidence-1","work_item_id":"item-1","file_name":"remote-approval.txt","size":12,"content_hash":"sha256:7af227b174cc44f1c369b575e2b77cac4744611cd2e2bf123ce63643fee0741b","content_base64":"cmVhbC1jb250ZW50"}"""))
        server.start()
        try {
            val client = HttpNodeClient(server.url("/").toString(), "token", OkHttpClient())
            val artifacts = client.artifacts("lane-1")
            assertEquals(listOf("evidence-1"), artifacts.map { it.id })
            assertEquals("remote-approval.txt", client.artifact("evidence-1").fileName)
            server.takeRequest()
            assertEquals("next", server.takeRequest().requestUrl?.queryParameter("cursor"))
            server.takeRequest()
            server.takeRequest()
            assertEquals("/v1/artifacts/evidence-1", server.takeRequest().path)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun saverRejectsBadBase64HashAndPathBeforeWriting() {
        val directory = Files.createTempDirectory("genome-artifact-test").toFile()
        val artifact = NodeArtifact(
            "evidence-1", "item-1", "artifact.txt", 12,
            "sha256:7af227b174cc44f1c369b575e2b77cac4744611cd2e2bf123ce63643fee0741b",
            "cmVhbC1jb250ZW50",
        )
        try {
            val saved = ArtifactSaver.save(artifact, "node-1", directory)
            assertEquals("real-content", saved.readText())
            for (invalid in listOf(
                artifact.copy(fileName = "../escape"),
                artifact.copy(contentBase64 = "!!!"),
                artifact.copy(contentHash = "sha256:wrong"),
                artifact.copy(size = 1),
            )) {
                try {
                    ArtifactSaver.save(invalid, "node-2", directory)
                    fail("非法产物不应保存：$invalid")
                } catch (_: IllegalArgumentException) {
                    // 预期在写入前拒绝。
                }
            }
            assertTrue(!java.io.File(directory, "Genome/node-2").exists())
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test
    fun proposalDecisionPreservesCurrentContentHash() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"items":[{"id":"proposal-1","action":"new_lane","objective":"真实任务","execution_input":"执行并验收","version":3,"content_hash":"sha256:current","created_at":"now","expires_at":null}]}"""))
        server.enqueue(json("""{"id":"proposal-1","approved":true,"status":"running","lane_id":"lane-1"}"""))
        server.start()
        try {
            val client = HttpNodeClient(server.url("/").toString(), "token", OkHttpClient(), OkHttpClient())
            val proposal = client.proposals().single()
            assertEquals(3UL, proposal.version)
            val decision = client.resolveProposal(proposal.id, true, proposal.contentHash)
            assertEquals("running", decision.status)
            server.takeRequest()
            val request = server.takeRequest()
            val body = request.body.readUtf8()
            assertTrue(body.contains("sha256:current"))
            assertTrue(body.contains("\"approved\":true"))
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun laneEventsAndFollowUpPreserveTargetLane() = runBlocking {
        val server = MockWebServer()
        server.enqueue(json("""{"items":[{"seq":2,"recorded_at":"now","role":"assistant","content_chars":4,"content_preview":"完成","tool_call_count":1}],"next_cursor":2,"has_more":false}"""))
        server.enqueue(json("""{"id":"follow-up-1","status":"waiting_confirmation","message":"待确认","lane_id":"lane-1","proposal_id":"proposal-2"}"""))
        server.start()
        try {
            val client = HttpNodeClient(server.url("/").toString(), "token", OkHttpClient(), OkHttpClient())
            val page = client.laneEvents("lane-1", null, 100)
            assertEquals(2UL, page.items.single().seq)
            val command = client.continueLane("follow-up-1", "lane-1", "补充说明")
            assertEquals("proposal-2", command.proposalID)
            server.takeRequest()
            val request = server.takeRequest()
            val body = request.body.readUtf8()
            assertTrue(body.contains("\"lane_id\":\"lane-1\""))
            assertTrue(body.contains("补充说明"))
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun revokedCredentialHasActionableMessage() = runBlocking {
        val server = MockWebServer()
        server.enqueue(
            json("""{"error":{"code":"unauthorized","message":"缺少有效的 Bearer 凭据"}}""")
                .setResponseCode(401)
        )
        server.start()
        try {
            val error = runCatching {
                HttpNodeClient(server.url("/").toString(), "revoked-token", OkHttpClient()).status()
            }.exceptionOrNull()
            assertTrue(error?.message?.contains("失效或被吊销") == true)
        } finally {
            server.shutdown()
        }
    }

    private fun json(body: String) = MockResponse()
        .setHeader("Content-Type", "application/json")
        .setBody(body)
}
