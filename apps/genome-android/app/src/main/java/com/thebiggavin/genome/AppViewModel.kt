package com.thebiggavin.genome

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import java.io.IOException
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking

data class AppUiState(
    val profiles: List<NodeProfile> = emptyList(),
    val profile: NodeProfile? = null,
    val status: NodeStatus? = null,
    val lanes: List<LaneSummary> = emptyList(),
    val isConnecting: Boolean = false,
    val isLoading: Boolean = false,
    val connectionError: String? = null,
    val showingSettings: Boolean = false,
    val editingProfile: NodeProfile? = null,
    val lastUpdated: Long? = null,
    val expandedLanes: Set<String> = emptySet(),
    val commandSubmission: Boolean = false,
    val laneEventSupport: Boolean = false,
    val laneContinueSupport: Boolean = false,
    val showingCommand: Boolean = false,
    val commandDraft: CommandDraft? = null,
    val isSubmitting: Boolean = false,
    val commandMessage: String? = null,
    val remoteApproval: Boolean = false,
    val showingApprovals: Boolean = false,
    val approvals: List<NodeApproval> = emptyList(),
    val isLoadingApprovals: Boolean = false,
    val approvalMessage: String? = null,
    val artifactDownload: Boolean = false,
    val artifactLane: LaneSummary? = null,
    val artifacts: List<EvidenceSummary> = emptyList(),
    val isLoadingArtifacts: Boolean = false,
    val artifactMessage: String? = null,
    val artifactResults: Map<String, String> = emptyMap(),
    val downloadingArtifacts: Set<String> = emptySet(),
    val showingProposals: Boolean = false,
    val proposals: List<NodeProposal> = emptyList(),
    val isLoadingProposals: Boolean = false,
    val proposalMessage: String? = null,
    val resolvingProposalID: String? = null,
    val detailLane: LaneSummary? = null,
    val laneEvents: List<SessionEventSummary> = emptyList(),
    val isLoadingLaneEvents: Boolean = false,
    val laneDetailMessage: String? = null,
    val followUpDraft: String = "",
    val isSendingFollowUp: Boolean = false,
    val lastFollowUpCommandID: String? = null,
)

class AppViewModel(
    private val profileStore: ProfileStore,
    private val credentials: CredentialStore,
    private val visitor: FrpVisitor,
    private val commandDrafts: CommandDraftStore,
    private val artifactDirectory: java.io.File,
    private val clientOverride: NodeClient? = null,
) : ViewModel() {
    var state by mutableStateOf(AppUiState())
        private set

    private var client: NodeClient? = null
    private var didLoad = false
    private var generation = 0

    fun load() {
        if (didLoad) return
        didLoad = true
        try {
            val registry = profileStore.load()
            state = state.copy(
                profiles = registry.profiles,
                profile = registry.selectedProfile,
                showingSettings = registry.profiles.isEmpty(),
            )
            if (registry.selectedProfile == null) showAddNode() else connect()
        } catch (error: Throwable) {
            state = state.copy(connectionError = "无法读取节点配置：${error.message}")
        }
    }

    fun showSettings() {
        state = state.copy(showingSettings = true, editingProfile = state.profile)
    }

    fun showAddNode() {
        state = state.copy(showingSettings = true, editingProfile = null)
    }

    fun dismissSettings() { state = state.copy(showingSettings = false) }

    fun showCommand() {
        val profile = state.profile ?: return
        if (!state.commandSubmission) return
        val draft = commandDrafts.load(profile.id) ?: CommandDraft(
            id = java.util.UUID.randomUUID().toString(),
            nodeID = profile.id,
            objective = "",
        )
        state = state.copy(showingCommand = true, commandDraft = draft, commandMessage = null)
    }

    fun updateCommandObjective(objective: String) {
        state.commandDraft?.let { state = state.copy(commandDraft = it.copy(objective = objective)) }
    }

    fun dismissCommand() { state = state.copy(showingCommand = false) }

    fun clearCommandDraft() {
        state.commandDraft?.let { commandDrafts.clear(it.nodeID) }
        state = state.copy(showingCommand = false, commandDraft = null, commandMessage = null)
    }

    fun submitCommand() {
        val profile = state.profile ?: return
        val draft = state.commandDraft ?: return
        val currentClient = client ?: return
        if (!state.commandSubmission || state.isSubmitting) return
        if (draft.objective.isBlank()) {
            state = state.copy(commandMessage = "请输入任务目标")
            return
        }
        try {
            commandDrafts.save(draft)
        } catch (error: Throwable) {
            state = state.copy(commandMessage = error.message)
            return
        }
        state = state.copy(isSubmitting = true, commandMessage = null)
        viewModelScope.launch {
            try {
                val command = currentClient.submitCommand(draft.id, draft.objective)
                if (state.profile?.id != draft.nodeID) return@launch
                state = state.copy(showingCommand = false, commandMessage = "${command.status} · ${command.message}")
                if (command.status != "running") {
                    commandDrafts.clear(draft.nodeID)
                    state = state.copy(commandDraft = null)
                }
                if (command.status == "waiting_confirmation") refresh()
            } catch (error: Throwable) {
                if (state.profile?.id == draft.nodeID) {
                    state = state.copy(commandMessage = error.message)
                }
            } finally {
                if (state.profile?.id == profile.id) {
                    state = state.copy(isSubmitting = false)
                }
            }
        }
    }

    fun showApprovals() {
        if (!state.remoteApproval) return
        state = state.copy(showingApprovals = true)
        refreshApprovals()
    }

    fun dismissApprovals() { state = state.copy(showingApprovals = false) }

    fun refreshApprovals() {
        val profile = state.profile ?: return
        val currentClient = client ?: return
        if (!state.remoteApproval) return
        state = state.copy(isLoadingApprovals = true)
        viewModelScope.launch {
            try {
                val records = currentClient.approvals()
                if (state.profile?.id == profile.id) {
                    state = state.copy(approvals = records, approvalMessage = null)
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id) state = state.copy(approvalMessage = error.message)
            } finally {
                if (state.profile?.id == profile.id) state = state.copy(isLoadingApprovals = false)
            }
        }
    }

    fun resolveApproval(approval: NodeApproval, approved: Boolean) {
        val profile = state.profile ?: return
        val currentClient = client ?: return
        if (!state.remoteApproval) return
        state = state.copy(isLoadingApprovals = true)
        viewModelScope.launch {
            try {
                val decision = currentClient.resolveApproval(approval.id, approved, approval.contentHash)
                if (state.profile?.id == profile.id) {
                    state = state.copy(
                        approvals = state.approvals.filterNot { it.id == approval.id },
                        approvalMessage = if (decision.approved) "已批准原请求" else "已拒绝原请求",
                    )
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id) state = state.copy(approvalMessage = error.message)
            } finally {
                if (state.profile?.id == profile.id) state = state.copy(isLoadingApprovals = false)
            }
        }
    }

    fun showArtifacts(lane: LaneSummary) {
        if (!state.artifactDownload) return
        state = state.copy(
            artifactLane = lane,
            artifacts = emptyList(),
            artifactResults = emptyMap(),
            artifactMessage = null,
        )
        refreshArtifacts()
    }

    fun dismissArtifacts() {
        state = state.copy(artifactLane = null, downloadingArtifacts = emptySet())
    }

    fun refreshArtifacts() {
        val profile = state.profile ?: return
        val lane = state.artifactLane ?: return
        val currentClient = client ?: return
        if (!state.artifactDownload) return
        state = state.copy(isLoadingArtifacts = true)
        viewModelScope.launch {
            try {
                val records = currentClient.artifacts(lane.id)
                if (state.profile?.id == profile.id && state.artifactLane?.id == lane.id) {
                    state = state.copy(
                        artifacts = records,
                        artifactMessage = if (records.isEmpty()) "这个 Lane 还没有可下载的验收产物" else null,
                    )
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id && state.artifactLane?.id == lane.id) {
                    state = state.copy(artifactMessage = error.message)
                }
            } finally {
                if (state.profile?.id == profile.id && state.artifactLane?.id == lane.id) {
                    state = state.copy(isLoadingArtifacts = false)
                }
            }
        }
    }

    fun downloadArtifact(record: EvidenceSummary) {
        val profile = state.profile ?: return
        val currentClient = client ?: return
        if (!state.artifactDownload || state.artifactLane == null || state.downloadingArtifacts.contains(record.id)) return
        state = state.copy(downloadingArtifacts = state.downloadingArtifacts + record.id)
        viewModelScope.launch {
            try {
                val artifact = currentClient.artifact(record.id)
                val saved = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
                    ArtifactSaver.save(artifact, profile.id, artifactDirectory)
                }
                if (state.profile?.id == profile.id && state.artifactLane != null) {
                    state = state.copy(
                        artifactResults = state.artifactResults + (record.id to "已保存：${saved.name}"),
                    )
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id && state.artifactLane != null) {
                    state = state.copy(
                        artifactResults = state.artifactResults + (record.id to (error.message ?: "下载失败")),
                    )
                }
            } finally {
                if (state.profile?.id == profile.id) {
                    state = state.copy(downloadingArtifacts = state.downloadingArtifacts - record.id)
                }
            }
        }
    }

    fun showProposals() {
        state = state.copy(showingProposals = true)
        refreshProposals()
    }

    fun dismissProposals() { state = state.copy(showingProposals = false) }

    fun refreshProposals() {
        val profile = state.profile ?: return
        val currentClient = client ?: return
        state = state.copy(isLoadingProposals = true)
        viewModelScope.launch {
            try {
                val records = currentClient.proposals()
                if (state.profile?.id == profile.id) {
                    state = state.copy(proposals = records, proposalMessage = null)
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id) state = state.copy(proposalMessage = error.message)
            } finally {
                if (state.profile?.id == profile.id) state = state.copy(isLoadingProposals = false)
            }
        }
    }

    fun resolveProposal(proposal: NodeProposal, approved: Boolean) {
        val profile = state.profile ?: return
        val currentClient = client ?: return
        if (!state.commandSubmission || state.resolvingProposalID != null) return
        state = state.copy(resolvingProposalID = proposal.id, proposalMessage = null)
        viewModelScope.launch {
            try {
                val decision = currentClient.resolveProposal(proposal.id, approved, proposal.contentHash)
                if (state.profile?.id == profile.id) {
                    state = state.copy(
                        proposals = state.proposals.filterNot { it.id == proposal.id },
                        proposalMessage = if (approved) "已确认，任务状态：${decision.status}" else "已拒绝该提案",
                    )
                    refresh()
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id) state = state.copy(proposalMessage = error.message)
            } finally {
                if (state.profile?.id == profile.id) state = state.copy(resolvingProposalID = null)
            }
        }
    }

    fun showTaskDetail(lane: LaneSummary) {
        if (!state.laneEventSupport) return
        val profile = state.profile ?: return
        val saved = commandDrafts.load(followUpDraftKey(profile.id, lane.id))
        state = state.copy(
            detailLane = lane,
            laneEvents = emptyList(),
            laneDetailMessage = saved?.let { "上次提交未确认受理，可使用原命令 ID 重试" },
            followUpDraft = saved?.objective ?: "",
            lastFollowUpCommandID = saved?.id,
        )
        refreshLaneEvents()
    }

    fun dismissTaskDetail() {
        state = state.copy(detailLane = null, isSendingFollowUp = false)
    }

    fun refreshLaneEvents() {
        val profile = state.profile ?: return
        val lane = state.detailLane ?: return
        val currentClient = client ?: return
        state = state.copy(isLoadingLaneEvents = true)
        viewModelScope.launch {
            try {
                var after: ULong? = null
                val records = mutableListOf<SessionEventSummary>()
                val identifiers = mutableSetOf<ULong>()
                var completed = false
                for (pageIndex in 0 until 100) {
                    val page = currentClient.laneEvents(lane.id, after, 100)
                    for (event in page.items) {
                        require(identifiers.add(event.seq)) { "节点返回了重复记录，已停止分页" }
                        records += event
                    }
                    if (!page.hasMore) {
                        completed = true
                        break
                    }
                    val next = page.nextCursor
                    require(next != null && next != after) { "节点分页游标无效" }
                    after = next
                }
                require(completed) { "任务时间线超过 100 页上限，请缩小读取范围" }
                if (state.profile?.id == profile.id && state.detailLane?.id == lane.id) {
                    state = state.copy(
                        laneEvents = records,
                        laneDetailMessage = if (records.isEmpty()) "还没有执行记录" else null,
                    )
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id && state.detailLane?.id == lane.id) {
                    state = state.copy(laneDetailMessage = error.message)
                }
            } finally {
                if (state.profile?.id == profile.id && state.detailLane?.id == lane.id) {
                    state = state.copy(isLoadingLaneEvents = false)
                }
            }
        }
    }

    fun updateFollowUp(text: String) {
        state = state.copy(followUpDraft = text)
    }

    fun sendFollowUp() {
        val profile = state.profile ?: return
        val lane = state.detailLane ?: return
        val currentClient = client ?: return
        if (!state.laneContinueSupport || state.isSendingFollowUp) return
        val objective = state.followUpDraft.trim()
        if (objective.isEmpty()) {
            state = state.copy(laneDetailMessage = "请输入要补充或追问的内容")
            return
        }
        val key = followUpDraftKey(profile.id, lane.id)
        val draft = try {
            followUpCommandDraft(
                commandDrafts.load(key), profile.id, lane.id, objective,
                java.util.UUID.randomUUID().toString(),
            ).also(commandDrafts::save)
        } catch (error: Throwable) {
            state = state.copy(laneDetailMessage = error.message)
            return
        }
        val id = draft.id
        state = state.copy(
            isSendingFollowUp = true,
            laneDetailMessage = null,
            lastFollowUpCommandID = id,
        )
        viewModelScope.launch {
            try {
                val command = currentClient.continueLane(id, lane.id, objective)
                if (state.profile?.id == profile.id && state.detailLane?.id == lane.id) {
                    commandDrafts.clear(key)
                    state = state.copy(
                        lastFollowUpCommandID = command.id,
                        followUpDraft = "",
                        laneDetailMessage = if (command.status == "waiting_confirmation") {
                            "补充要求已形成新提案，请到“待我处理”确认后执行"
                        } else command.message,
                    )
                    refresh()
                }
            } catch (error: Throwable) {
                if (state.profile?.id == profile.id && state.detailLane?.id == lane.id) {
                    state = state.copy(
                        laneDetailMessage = "${error.message}；重试将沿用原命令 ID",
                    )
                }
            } finally {
                if (state.profile?.id == profile.id) state = state.copy(isSendingFollowUp = false)
            }
        }
    }

    fun selectNode(id: String) {
        if (id == state.profile?.id) return
        try {
            val registry = NodeRegistry(state.profiles, state.profile?.id).select(id)
            val selected = registry.selectedProfile ?: return
            profileStore.save(registry)
            state = state.copy(
                profile = selected,
                expandedLanes = emptySet(),
                showingCommand = false,
                commandDraft = null,
                commandMessage = null,
                isSubmitting = false,
                showingApprovals = false,
                approvals = emptyList(),
                approvalMessage = null,
                isLoadingApprovals = false,
                artifactLane = null,
                artifacts = emptyList(),
                artifactResults = emptyMap(),
                artifactMessage = null,
                downloadingArtifacts = emptySet(),
                isLoadingArtifacts = false,
                showingProposals = false,
                proposals = emptyList(),
                proposalMessage = null,
                isLoadingProposals = false,
                resolvingProposalID = null,
                detailLane = null,
                laneEvents = emptyList(),
                laneDetailMessage = null,
                followUpDraft = "",
                lastFollowUpCommandID = null,
                isLoadingLaneEvents = false,
                isSendingFollowUp = false,
            )
            connect()
        } catch (error: Throwable) {
            state = state.copy(connectionError = "无法保存节点选择：${error.message}")
        }
    }

    fun toggleLane(id: String) {
        state = state.copy(expandedLanes = state.expandedLanes.toMutableSet().apply {
            if (!add(id)) remove(id)
        })
    }

    fun connect() {
        viewModelScope.launch {
            val current = ++generation
            val profile = state.profile ?: run {
                showAddNode()
                return@launch
            }
            client = null
            state = state.copy(
                status = null,
                lanes = emptyList(),
                lastUpdated = null,
                commandSubmission = false,
                laneEventSupport = false,
                laneContinueSupport = false,
                remoteApproval = false,
                artifactDownload = false,
                isConnecting = true,
                isLoading = false,
                connectionError = null,
            )
            try {
                val token = credentials.get(CredentialStore.gatewayAccount(profile.id))
                val secret = credentials.get(CredentialStore.frpAccount(profile.id))
                if (token == null || secret == null) throw IOException("请配置网关 token 和 frp secretKey")
                val frpsToken = credentials.get(CredentialStore.frpsAuthAccount(profile.id))
                visitor.stop()
                val url = visitor.start(profile, secret, frpsToken)
                if (current != generation) return@launch
                client = clientOverride ?: HttpNodeClient(url, token)
                loadNodes(current)
            } catch (error: Throwable) {
                if (current == generation) {
                    state = state.copy(isConnecting = false, isLoading = false, connectionError = error.message)
                }
            }
        }
    }

    fun refresh() {
        val existing = client
        if (existing == null) {
            connect()
            return
        }
        val current = ++generation
        viewModelScope.launch { loadNodes(current) }
    }

    private suspend fun loadNodes(current: Int) {
        val currentClient = client ?: return
        state = state.copy(isLoading = true)
        try {
            coroutineScope {
                val status = async { currentClient.status() }
                val lanes = async { currentClient.allLanes() }
                val capabilities = async { currentClient.capabilities() }
                val result = Triple(status.await(), lanes.await(), capabilities.await())
                if (current != generation) return@coroutineScope
                state = state.copy(
                    status = result.first,
                    lanes = result.second,
                    commandSubmission = result.third.commandSubmission,
                    laneEventSupport = result.third.laneEventSupport,
                    laneContinueSupport = result.third.laneContinueSupport,
                    remoteApproval = result.third.remoteApproval,
                    artifactDownload = result.third.artifactDownload,
                    isConnecting = false,
                    isLoading = false,
                    connectionError = null,
                    lastUpdated = System.currentTimeMillis(),
                )
            }
        } catch (error: Throwable) {
            if (current == generation) {
                state = state.copy(isConnecting = false, isLoading = false, connectionError = error.message)
            }
        }
    }

    fun saveProfile(draft: NodeProfile, gatewayToken: String, frpSecret: String, frpsToken: String) {
        viewModelScope.launch {
            try {
                ProfileValidation.validate(draft)
                if (gatewayToken.isNotEmpty()) {
                    credentials.set(gatewayToken, CredentialStore.gatewayAccount(draft.id))
                }
                if (frpSecret.isNotEmpty()) credentials.set(frpSecret, CredentialStore.frpAccount(draft.id))
                if (frpsToken.isNotEmpty()) credentials.set(frpsToken, CredentialStore.frpsAuthAccount(draft.id))
                if (credentials.get(CredentialStore.gatewayAccount(draft.id)) == null ||
                    credentials.get(CredentialStore.frpAccount(draft.id)) == null
                ) throw IOException("请配置网关 token 和 frp secretKey")
                val registry = NodeRegistry(state.profiles, state.profile?.id).upsert(draft)
                profileStore.save(registry)
                state = state.copy(
                    profiles = registry.profiles,
                    profile = draft,
                    showingSettings = false,
                    editingProfile = null,
                )
                connect()
            } catch (error: Throwable) {
                state = state.copy(connectionError = error.message)
            }
        }
    }

    override fun onCleared() {
        runBlocking { visitor.stop() }
        super.onCleared()
    }

    companion object {
        fun factory(context: Context): ViewModelProvider.Factory = object : ViewModelProvider.Factory {
            override fun <T : ViewModel> create(modelClass: Class<T>): T {
                val appContext = context.applicationContext
                @Suppress("UNCHECKED_CAST")
                return AppViewModel(
                    ProfileStore(appContext),
                    CredentialStore(appContext),
                    GoFrpVisitor(),
                    CommandDraftStore(appContext),
                    appContext.filesDir,
                ) as T
            }
        }
    }
}
