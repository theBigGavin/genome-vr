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
)

class AppViewModel(
    private val profileStore: ProfileStore,
    private val credentials: CredentialStore,
    private val visitor: FrpVisitor,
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

    fun selectNode(id: String) {
        if (id == state.profile?.id) return
        try {
            val registry = NodeRegistry(state.profiles, state.profile?.id).select(id)
            val selected = registry.selectedProfile ?: return
            profileStore.save(registry)
            state = state.copy(profile = selected, expandedLanes = emptySet())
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
                client = HttpNodeClient(url, token)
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
                val result = status.await() to lanes.await()
                if (current != generation) return@coroutineScope
                state = state.copy(
                    status = result.first,
                    lanes = result.second,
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
                ) as T
            }
        }
    }
}
