package com.thebiggavin.genome

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

val GenomeJson: Json = Json { ignoreUnknownKeys = true }

@Serializable
data class NodeStatus(
    val version: String,
    val model: String,
    val session: String,
    val lanes: Int,
    @SerialName("background_active") val backgroundActive: Int,
    @SerialName("pending_proposals") val pendingProposals: Int,
    @SerialName("pending_approval_count") val pendingApprovalCount: Int,
    @SerialName("tool_count") val toolCount: Int,
)

@Serializable
data class LaneSummary(
    val id: String,
    val objective: String,
    val summary: String? = null,
    @SerialName("updated_at") val updatedAt: String,
    @SerialName("latest_work_status") val latestWorkStatus: String? = null,
)

@Serializable
data class SessionEventSummary(
    val seq: ULong,
    @SerialName("recorded_at") val recordedAt: String? = null,
    val role: String,
    @SerialName("content_chars") val contentChars: Int,
    @SerialName("content_preview") val contentPreview: String,
    @SerialName("tool_call_count") val toolCallCount: Int,
)

@Serializable
data class Page<T>(val items: List<T>, @SerialName("next_cursor") val nextCursor: String? = null, @SerialName("has_more") val hasMore: Boolean)

@Serializable
data class EventPage<T>(val items: List<T>, @SerialName("next_cursor") val nextCursor: ULong? = null, @SerialName("has_more") val hasMore: Boolean)

@Serializable
data class NodeProfile(
    var id: String,
    var name: String,
    var frpsHost: String,
    var frpsPort: Int,
    var serverName: String,
    var visitorPort: Int,
) {
    companion object {
        val initial = NodeProfile("mini1", "mini1", "", 7000, "genome-mini1", 28080)
    }
}

@Serializable
data class NodeErrorResponse(val error: Detail) {
    @Serializable
    data class Detail(val code: String, val message: String)
}

object ProfileValidation {
    fun validate(profile: NodeProfile) {
        require(
            profile.id.isNotBlank() && profile.name.isNotBlank() &&
                profile.frpsHost.isNotBlank() && profile.serverName.isNotBlank()
        ) { "节点名称、frps 地址和 serverName 不能为空" }
        require(profile.frpsPort in 1..65535 && profile.visitorPort in 1..65535) {
            "端口必须在 1–65535 之间"
        }
    }
}
