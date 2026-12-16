package com.thebiggavin.genome

import java.io.IOException
import java.net.Proxy
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.serializer
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.ResponseBody

interface NodeClient {
    suspend fun capabilities(): NodeCapabilities
    suspend fun status(): NodeStatus
    suspend fun allLanes(): List<LaneSummary>
    suspend fun sessionEvents(id: String, after: ULong?, limit: Int): EventPage<SessionEventSummary>
    suspend fun submitCommand(id: String, objective: String): NodeCommand
    suspend fun continueLane(id: String, laneID: String, objective: String): NodeCommand
    suspend fun laneEvents(id: String, after: ULong?, limit: Int): EventPage<SessionEventSummary>
    suspend fun commandStatus(id: String): NodeCommand
    suspend fun approvals(): List<NodeApproval>
    suspend fun resolveApproval(id: String, approved: Boolean, contentHash: String): NodeApprovalDecision
    suspend fun proposals(): List<NodeProposal>
    suspend fun resolveProposal(id: String, approved: Boolean, contentHash: String): NodeProposalDecision
    suspend fun artifacts(laneID: String): List<EvidenceSummary>
    suspend fun artifact(id: String): NodeArtifact
}

class HttpNodeClient(
    private val baseUrl: String,
    private val token: String,
    private val client: OkHttpClient = defaultHttpClient(),
    private val commandClient: OkHttpClient = defaultCommandHttpClient(),
) : NodeClient {
    override suspend fun capabilities(): NodeCapabilities = get("/v1/version", emptyMap())

    override suspend fun status(): NodeStatus = get("/v1/status", emptyMap())

    override suspend fun allLanes(): List<LaneSummary> {
        var cursor: String? = null
        val records = mutableListOf<LaneSummary>()
        val identifiers = mutableSetOf<String>()
        repeat(100) {
            val query = mutableMapOf("limit" to "100")
            cursor?.let { query["cursor"] = it }
            val page: Page<LaneSummary> = get("/v1/lanes", query)
            for (lane in page.items) {
                require(identifiers.add(lane.id)) { "节点返回了重复记录，已停止分页" }
                records += lane
            }
            if (!page.hasMore) return records
            val next = page.nextCursor
            require(!next.isNullOrEmpty() && next != cursor) { "节点分页游标无效" }
            cursor = next
        }
        throw IOException("节点分页超过 100 页上限")
    }

    override suspend fun sessionEvents(id: String, after: ULong?, limit: Int): EventPage<SessionEventSummary> {
        val query = mutableMapOf("limit" to limit.toString())
        after?.let { query["after"] = it.toString() }
        return get("/v1/sessions/$id/events", query)
    }

    override suspend fun laneEvents(id: String, after: ULong?, limit: Int): EventPage<SessionEventSummary> {
        val query = mutableMapOf("limit" to limit.toString())
        after?.let { query["after"] = it.toString() }
        return get("/v1/lanes/$id/events", query)
    }

    override suspend fun submitCommand(id: String, objective: String): NodeCommand =
        submitCommand(id, objective, null)

    override suspend fun continueLane(id: String, laneID: String, objective: String): NodeCommand =
        submitCommand(id, objective, laneID)

    private suspend fun submitCommand(id: String, objective: String, laneID: String?): NodeCommand {
        val payload = buildJsonObject {
            put("command_id", id)
            put("objective", objective)
            laneID?.let { put("lane_id", it) }
        }
        val request = Request.Builder()
            .url(baseUrl.toHttpUrl().newBuilder().encodedPath("/v1/commands").build())
            .post(
                GenomeJson.encodeToString(JsonObject.serializer(), payload)
                    .toRequestBody("application/json".toMediaType())
            )
            .header("Authorization", "Bearer $token")
            .header("X-Genome-Protocol", "1")
            .header("Accept", "application/json")
            .build()
        val response = execute(request, command = true)
        return GenomeJson.decodeFromString(NodeCommand.serializer(), response)
    }

    override suspend fun commandStatus(id: String): NodeCommand = get("/v1/commands/$id", emptyMap())

    override suspend fun approvals(): List<NodeApproval> {
        val page: ApprovalPage = get("/v1/approvals", emptyMap())
        return page.items
    }

    override suspend fun resolveApproval(id: String, approved: Boolean, contentHash: String): NodeApprovalDecision {
        val payload = buildJsonObject {
            put("approved", approved)
            put("content_hash", contentHash)
        }
        val request = Request.Builder()
            .url(baseUrl.toHttpUrl().newBuilder().encodedPath("/v1/approvals/$id").build())
            .post(
                GenomeJson.encodeToString(JsonObject.serializer(), payload)
                    .toRequestBody("application/json".toMediaType())
            )
            .header("Authorization", "Bearer $token")
            .header("X-Genome-Protocol", "1")
            .header("Accept", "application/json")
            .build()
        val response = execute(request, command = true)
        return GenomeJson.decodeFromString(NodeApprovalDecision.serializer(), response)
    }

    override suspend fun proposals(): List<NodeProposal> {
        val page: ProposalPage = get("/v1/proposals", emptyMap())
        return page.items
    }

    override suspend fun resolveProposal(id: String, approved: Boolean, contentHash: String): NodeProposalDecision {
        val payload = buildJsonObject {
            put("approved", approved)
            put("content_hash", contentHash)
        }
        val request = Request.Builder()
            .url(baseUrl.toHttpUrl().newBuilder().encodedPath("/v1/proposals/$id").build())
            .post(
                GenomeJson.encodeToString(JsonObject.serializer(), payload)
                    .toRequestBody("application/json".toMediaType())
            )
            .header("Authorization", "Bearer $token")
            .header("X-Genome-Protocol", "1")
            .header("Accept", "application/json")
            .build()
        val response = execute(request, command = true)
        return GenomeJson.decodeFromString(NodeProposalDecision.serializer(), response)
    }

    override suspend fun artifacts(laneID: String): List<EvidenceSummary> {
        val items = allItems<NodeWorkItem>("/v1/lanes/$laneID/work-items")
        val records = mutableListOf<EvidenceSummary>()
        val identifiers = mutableSetOf<String>()
        for (item in items) {
            val evidence = allItems<EvidenceSummary>("/v1/work-items/${item.id}/evidence")
            for (record in evidence) {
                if (record.kind == "acceptance_success" && isRelativeArtifact(record.artifactLocation)) {
                    require(identifiers.add(record.id)) { "节点返回了重复记录，已停止分页" }
                    records += record
                }
            }
        }
        return records.sortedWith(compareByDescending<EvidenceSummary> { it.createdAt }.thenByDescending { it.id })
    }

    override suspend fun artifact(id: String): NodeArtifact =
        get("/v1/artifacts/$id", emptyMap(), serializer(), 96 * 1024 * 1024)

    private suspend inline fun <reified T> allItems(path: String): List<T> {
        var cursor: String? = null
        val records = mutableListOf<T>()
        repeat(100) {
            val query = mutableMapOf("limit" to "100")
            cursor?.let { query["cursor"] = it }
            val page: Page<T> = get(path, query)
            records += page.items
            if (!page.hasMore) return records
            val next = page.nextCursor
            require(!next.isNullOrEmpty() && next != cursor) { "节点分页游标无效" }
            cursor = next
        }
        throw IOException("节点分页超过 100 页上限")
    }

    private fun isRelativeArtifact(location: String): Boolean =
        location.isNotEmpty() && !location.startsWith('/') && !location.contains("://") &&
            !location.contains('\\') && !location.split('/').contains("..")

    private suspend inline fun <reified T> get(
        path: String,
        query: Map<String, String>,
        responseLimit: Int = 1_048_576,
    ): T = get(path, query, serializer(), responseLimit)

    private suspend fun <T> get(
        path: String,
        query: Map<String, String>,
        serializer: KSerializer<T>,
        responseLimit: Int = 1_048_576,
    ): T {
        val builder = baseUrl.toHttpUrl().newBuilder().encodedPath(path)
        query.forEach { (name, value) -> builder.addQueryParameter(name, value) }
        val request = Request.Builder()
            .url(builder.build())
            .get()
            .header("Authorization", "Bearer $token")
            .header("X-Genome-Protocol", "1")
            .header("Accept", "application/json")
            .build()
        val body = execute(request, responseLimit = responseLimit)
        return GenomeJson.decodeFromString(serializer, body)
    }

    private suspend fun execute(
        request: Request,
        command: Boolean = false,
        responseLimit: Int = 1_048_576,
    ): String = suspendCancellableCoroutine { continuation ->
            val call = (if (command) commandClient else client).newCall(request)
            continuation.invokeOnCancellation { call.cancel() }
            call.enqueue(object : Callback {
                override fun onFailure(call: Call, error: IOException) {
                    if (continuation.isActive) continuation.resumeWith(Result.failure(error))
                }

                override fun onResponse(call: Call, response: Response) {
                    try {
                        response.use {
                            val bytes = it.body.readBounded(responseLimit)
                            val text = bytes.toString(Charsets.UTF_8)
                            if (!it.isSuccessful) {
                                val message = if (it.code == 401) {
                                    "设备凭据已失效或被吊销，请重新配置该设备的独立 token"
                                } else {
                                    runCatching {
                                        GenomeJson.decodeFromString(NodeErrorResponse.serializer(), text).error.message
                                    }.getOrDefault("HTTP ${it.code}")
                                }
                                continuation.resumeWith(Result.failure(IOException(message)))
                                return
                            }
                            continuation.resumeWith(Result.success(text))
                        }
                    } catch (error: Throwable) {
                        if (continuation.isActive) continuation.resumeWith(Result.failure(error))
                    }
                }
            })
        }

    companion object {
        fun defaultHttpClient(): OkHttpClient = OkHttpClient.Builder()
            .proxy(Proxy.NO_PROXY)
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(10, TimeUnit.SECONDS)
            .callTimeout(30, TimeUnit.SECONDS)
            .build()

        fun defaultCommandHttpClient(): OkHttpClient = OkHttpClient.Builder()
            .proxy(Proxy.NO_PROXY)
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(600, TimeUnit.SECONDS)
            .callTimeout(600, TimeUnit.SECONDS)
            .build()
    }
}

private fun ResponseBody?.readBounded(limit: Int): ByteArray {
    requireNotNull(this) { "节点返回了空响应" }
    val output = java.io.ByteArrayOutputStream()
    val buffer = ByteArray(8192)
    byteStream().use { input ->
        while (output.size() <= limit) {
            val count = input.read(buffer, 0, minOf(buffer.size, limit + 1 - output.size()))
            if (count < 0) break
            output.write(buffer, 0, count)
        }
    }
    val bytes = output.toByteArray()
    require(bytes.size <= limit) {
        if (limit == 1_048_576) "节点响应超过 1 MiB 上限" else "节点响应超过 $limit 字节上限"
    }
    return bytes
}
