package com.thebiggavin.genome

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

val GenomeJson: Json = Json { ignoreUnknownKeys = true }

@Serializable
data class CommandDraft(val id: String, val nodeID: String, val objective: String)

fun followUpDraftKey(nodeID: String, laneID: String): String = "follow-up:$nodeID:$laneID"

fun followUpCommandDraft(
    existing: CommandDraft?,
    nodeID: String,
    laneID: String,
    objective: String,
    newID: String,
): CommandDraft {
    val key = followUpDraftKey(nodeID, laneID)
    return existing?.takeIf { it.nodeID == key && it.objective == objective }
        ?: CommandDraft(id = newID, nodeID = key, objective = objective)
}

@Serializable
data class NodeCapabilities(
    @SerialName("command_submission") val commandSubmission: Boolean = false,
    @SerialName("remote_approval") val remoteApproval: Boolean = false,
    @SerialName("artifact_download") val artifactDownload: Boolean = false,
    val capabilities: List<String> = emptyList(),
) {
    val laneEventSupport: Boolean get() = capabilities.contains("lane_events")
    val laneContinueSupport: Boolean get() = commandSubmission && capabilities.contains("lane_continue")
}

@Serializable
data class NodeWorkItem(val id: String)

@Serializable
data class EvidenceSummary(
    val id: String,
    @SerialName("work_item_id") val workItemID: String,
    val kind: String,
    @SerialName("artifact_location") val artifactLocation: String,
    @SerialName("content_hash") val contentHash: String,
    val description: String,
    @SerialName("created_at") val createdAt: String,
)

@Serializable
data class NodeArtifact(
    val id: String,
    @SerialName("work_item_id") val workItemID: String,
    @SerialName("file_name") val fileName: String,
    val size: Long,
    @SerialName("content_hash") val contentHash: String,
    @SerialName("content_base64") val contentBase64: String,
)

@Serializable
data class NodeApproval(
    val id: String,
    val kind: String,
    val detail: String,
    @SerialName("content_hash") val contentHash: String,
)

@Serializable
data class ApprovalPage(val items: List<NodeApproval>)

@Serializable
data class NodeApprovalDecision(val id: String, val approved: Boolean)

@Serializable
data class NodeProposal(
    val id: String,
    val action: String,
    val objective: String,
    @SerialName("execution_input") val executionInput: String,
    val version: ULong,
    @SerialName("content_hash") val contentHash: String,
    @SerialName("created_at") val createdAt: String,
    @SerialName("expires_at") val expiresAt: String? = null,
)

@Serializable
data class ProposalPage(val items: List<NodeProposal>)

@Serializable
data class NodeProposalDecision(
    val id: String,
    val approved: Boolean,
    val status: String,
    @SerialName("lane_id") val laneID: String? = null,
)

@Serializable
data class NodeCommand(
    val id: String,
    val status: String,
    val message: String,
    @SerialName("lane_id") val laneID: String? = null,
    @SerialName("proposal_id") val proposalID: String? = null,
)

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
data class NodeRegistry(
    val profiles: List<NodeProfile> = emptyList(),
    @SerialName("selected_node_id") val selectedNodeID: String? = null,
) {
    val selectedProfile: NodeProfile?
        get() = profiles.firstOrNull { it.id == selectedNodeID }

    fun upsert(profile: NodeProfile): NodeRegistry {
        require(profiles.none { it.id != profile.id && it.serverName == profile.serverName }) {
            "serverName 已被其他节点使用"
        }
        require(profiles.none { it.id != profile.id && it.visitorPort == profile.visitorPort }) {
            "visitor 端口已被其他节点使用"
        }
        val updated = profiles.toMutableList()
        val index = updated.indexOfFirst { it.id == profile.id }
        if (index >= 0) updated[index] = profile else updated += profile
        return NodeRegistry(updated, profile.id)
    }

    fun select(id: String): NodeRegistry =
        if (profiles.any { it.id == id }) copy(selectedNodeID = id) else this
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
