package com.thebiggavin.genome

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.List
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.text.DateFormat
import java.util.Date

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainScreen(model: AppViewModel) {
    val state = model.state
    var nodeMenuExpanded by remember { mutableStateOf(false) }
    Scaffold(
        containerColor = DesignTokens.background(),
        topBar = {
            TopAppBar(
                title = { Text("Genome", fontWeight = FontWeight.Bold) },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                actions = {
                    IconButton(
                        onClick = model::showApprovals,
                        enabled = state.remoteApproval && !state.isConnecting,
                        modifier = Modifier.testTag("show-approvals-button"),
                    ) { Icon(Icons.Default.CheckCircle, contentDescription = "远程审批") }
                    IconButton(
                        onClick = model::showCommand,
                        enabled = state.commandSubmission && !state.isConnecting,
                        modifier = Modifier.testTag("show-command-button"),
                    ) { Icon(Icons.Default.Add, contentDescription = "提交任务") }
                    Box {
                        IconButton(
                            onClick = { nodeMenuExpanded = true },
                            modifier = Modifier.testTag("node-switcher"),
                        ) { Icon(Icons.Default.List, contentDescription = "节点列表") }
                        DropdownMenu(
                            expanded = nodeMenuExpanded,
                            onDismissRequest = { nodeMenuExpanded = false },
                        ) {
                            state.profiles.forEach { profile ->
                                DropdownMenuItem(
                                    text = {
                                        Text(if (profile.id == state.profile?.id) "✓ ${profile.name}" else profile.name)
                                    },
                                    onClick = {
                                        nodeMenuExpanded = false
                                        model.selectNode(profile.id)
                                    },
                                    modifier = Modifier.testTag("select-node-${profile.id}"),
                                )
                            }
                            DropdownMenuItem(
                                text = { Text("添加节点") },
                                onClick = {
                                    nodeMenuExpanded = false
                                    model.showAddNode()
                                },
                                modifier = Modifier.testTag("add-node-button"),
                            )
                        }
                    }
                    IconButton(
                        onClick = model::refresh,
                        enabled = !state.isConnecting && state.profile != null,
                        modifier = Modifier.testTag("refresh-button"),
                    ) { Icon(Icons.Default.Refresh, contentDescription = "刷新节点") }
                    IconButton(onClick = model::showSettings, modifier = Modifier.testTag("settings-button")) {
                        Icon(Icons.Default.Settings, contentDescription = "节点设置")
                    }
                },
            )
        },
    ) { insets ->
        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(insets).testTag("main-content"),
            contentPadding = androidx.compose.foundation.layout.PaddingValues(DesignTokens.screenPadding),
            verticalArrangement = Arrangement.spacedBy(DesignTokens.sectionSpacing),
        ) {
            item { ConnectionHeader(state) }
            state.connectionError?.let { error -> item { ErrorCard(error, model::connect) } }
            state.commandMessage?.let { message ->
                item {
                    Card(
                        shape = RoundedCornerShape(DesignTokens.rowRadius),
                        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
                    ) {
                        Text(
                            message,
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(max = 180.dp)
                                .verticalScroll(rememberScrollState())
                                .padding(DesignTokens.rowSpacing)
                                .testTag("command-result"),
                            color = DesignTokens.text(),
                        )
                    }
                }
            }
            if (state.profile == null) {
                item {
                    Column(
                        modifier = Modifier.fillMaxWidth().padding(vertical = DesignTokens.sectionSpacing),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
                    ) {
                        Text("还没有节点", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                        Text("先配置 mini1 和独立凭据，再建立只读连接。", color = DesignTokens.textSecondary())
                        Button(onClick = model::showAddNode, modifier = Modifier.testTag("configure-node-button")) {
                            Text("配置 mini1")
                        }
                    }
                }
            } else {
                item { ActionRequiredSection(state, model) }
                item { LanesSection(state, model) }
                item { StatusSection(state) }
            }
        }
    }
    if (state.showingSettings) NodeSettingsDialog(model)
    if (state.showingCommand) CommandDialog(model)
    if (state.showingApprovals) ApprovalsDialog(model)
    if (state.showingProposals) ProposalsDialog(model)
    if (state.artifactLane != null) ArtifactsDialog(model)
    if (state.detailLane != null) TaskDetailDialog(model)
}

@Composable
private fun ConnectionHeader(state: AppUiState) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.semantics(mergeDescendants = true) {}.testTag("connection-header"),
    ) {
        Box(
            modifier = Modifier
                .size(DesignTokens.connectionIcon)
                .background(DesignTokens.accentSoft(), RoundedCornerShape(DesignTokens.mediumSpacing)),
            contentAlignment = Alignment.Center,
        ) { Icon(Icons.Default.Info, contentDescription = null, tint = DesignTokens.accent()) }
        Spacer(Modifier.size(DesignTokens.mediumSpacing))
        Column(modifier = Modifier.weight(1f)) {
            Text(state.profile?.name ?: "未配置节点", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            Text(
                when {
                    state.isConnecting || state.isLoading -> "正在通过 STCP 读取节点"
                    state.connectionError != null -> "连接需要处理"
                    state.status != null -> if (state.commandSubmission) "STCP · 已同步" else "STCP · 只读 · 已同步"
                    else -> "仅读取，不提交任务"
                },
                style = MaterialTheme.typography.bodyMedium,
                color = DesignTokens.textSecondary(),
            )
        }
        Box(
            Modifier.size(DesignTokens.statusDot).background(
                if (state.connectionError != null) DesignTokens.warning()
                else if (state.status == null) DesignTokens.textSecondary()
                else DesignTokens.success(),
                CircleShape,
            )
        )
    }
}

@Composable
private fun ErrorCard(message: String, retry: () -> Unit) {
    Card(
        shape = RoundedCornerShape(DesignTokens.rowRadius),
        colors = CardDefaults.cardColors(containerColor = DesignTokens.warningSoft()),
    ) {
        Column(
            modifier = Modifier.padding(DesignTokens.rowSpacing),
            verticalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing),
        ) {
            Row(horizontalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing)) {
                Icon(Icons.Default.Warning, contentDescription = null, tint = DesignTokens.warning())
                Text(message, color = DesignTokens.text(), modifier = Modifier.weight(1f))
            }
            TextButton(onClick = retry, modifier = Modifier.testTag("retry-connection-button")) { Text("重试连接") }
        }
    }
}

@Composable
private fun ActionRequiredSection(state: AppUiState, model: AppViewModel) {
    val status = state.status ?: return
    if (status.pendingProposals + status.pendingApprovalCount <= 0) return
    Column(verticalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing)) {
        Text("待我处理", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
        if (status.pendingProposals > 0) {
            TextButton(
                onClick = model::showProposals,
                modifier = Modifier.fillMaxWidth().background(DesignTokens.warningSoft(), RoundedCornerShape(DesignTokens.rowRadius)).testTag("show-proposals-button"),
            ) { Text("${status.pendingProposals} 个执行计划等待确认") }
        }
        if (status.pendingApprovalCount > 0) {
            TextButton(
                onClick = model::showApprovals,
                modifier = Modifier.fillMaxWidth().background(DesignTokens.warningSoft(), RoundedCornerShape(DesignTokens.rowRadius)).testTag("action-approvals-button"),
            ) { Text("${status.pendingApprovalCount} 个工具操作等待批准") }
        }
    }
}

@Composable
private fun StatusSection(state: AppUiState) {
    Card(
        modifier = Modifier.testTag("node-status"),
        shape = RoundedCornerShape(DesignTokens.cardRadius),
        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
    ) {
        Column(
            modifier = Modifier.padding(DesignTokens.screenPadding),
            verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
        ) {
            Text("节点信息", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            state.status?.let { status ->
                Text(
                    "${status.lanes} 个任务 · ${status.backgroundActive} 个执行中",
                    style = MaterialTheme.typography.bodyMedium,
                    color = DesignTokens.text(),
                )
                Text(
                    "${status.version} · ${status.model}",
                    style = MaterialTheme.typography.bodySmall,
                    color = DesignTokens.textSecondary(),
                )
            } ?: if (state.isLoading) {
                Row(horizontalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing)) {
                    CircularProgressIndicator(Modifier.size(DesignTokens.screenPadding), strokeWidth = DesignTokens.smallSpacing / 4)
                    Text("正在读取真实节点状态", color = DesignTokens.textSecondary())
                }
            } else Unit
            state.lastUpdated?.let {
                Text(
                    "更新于 ${DateFormat.getTimeInstance().format(Date(it))}",
                    style = MaterialTheme.typography.labelSmall,
                    color = DesignTokens.textSecondary(),
                )
            }
        }
    }
}

@Composable
private fun Metric(title: String, value: Int, icon: ImageVector, modifier: Modifier = Modifier) {
    Card(
        modifier = modifier,
        shape = RoundedCornerShape(DesignTokens.metricRadius),
        colors = CardDefaults.cardColors(containerColor = DesignTokens.surfaceSubtle()),
    ) {
        Row(modifier = Modifier.padding(DesignTokens.mediumSpacing), verticalAlignment = Alignment.CenterVertically) {
            Icon(icon, contentDescription = null, tint = DesignTokens.accent())
            Spacer(Modifier.size(DesignTokens.smallSpacing))
            Column {
                Text("$value", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                Text(title, style = MaterialTheme.typography.labelMedium, color = DesignTokens.textSecondary())
            }
        }
    }
}

@Composable
private fun LanesSection(state: AppUiState, model: AppViewModel) {
    Column(verticalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing)) {
        Text("任务", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
        if (state.lanes.isEmpty() && state.status != null && !state.isLoading) {
            Column(
                modifier = Modifier.fillMaxWidth().height(180.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Text("暂无任务", style = MaterialTheme.typography.titleMedium)
                Text("节点还没有 Lane；这里只展示真实工作记录。", color = DesignTokens.textSecondary())
            }
        }
        state.lanes.forEach { lane ->
            LaneRow(
                lane = lane,
                expanded = state.expandedLanes.contains(lane.id),
                artifactDownload = state.artifactDownload,
                laneEventSupport = state.laneEventSupport,
                onToggle = { model.toggleLane(lane.id) },
                onShowArtifacts = { model.showArtifacts(lane) },
                onShowDetail = { model.showTaskDetail(lane) },
            )
        }
        Text("只读摘要 · 不保存节点完整历史", style = MaterialTheme.typography.labelSmall, color = DesignTokens.textSecondary())
    }
}

@Composable
private fun LaneRow(
    lane: LaneSummary,
    expanded: Boolean,
    artifactDownload: Boolean,
    laneEventSupport: Boolean,
    onToggle: () -> Unit,
    onShowArtifacts: () -> Unit,
    onShowDetail: () -> Unit,
) {
    val statusColor = when (LanePresentation.statusKind(lane.latestWorkStatus)) {
        LaneStatusKind.SUCCESS -> DesignTokens.success()
        LaneStatusKind.FAILURE -> DesignTokens.error()
        LaneStatusKind.WARNING -> DesignTokens.warning()
        LaneStatusKind.ACTIVE -> DesignTokens.accent()
    }
    Card(
        modifier = Modifier.fillMaxWidth().testTag("lane-${lane.id}"),
        shape = RoundedCornerShape(DesignTokens.rowRadius),
        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
        onClick = onToggle,
    ) {
        Column(modifier = Modifier.padding(DesignTokens.rowSpacing), verticalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing)) {
            Row(modifier = Modifier.fillMaxWidth()) {
                Text(LanePresentation.statusText(lane.latestWorkStatus), style = MaterialTheme.typography.labelMedium, color = statusColor)
                Spacer(Modifier.weight(1f))
                Text(
                    LanePresentation.timestamp(lane.updatedAt),
                    style = MaterialTheme.typography.labelSmall,
                    color = DesignTokens.textSecondary(),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Spacer(Modifier.size(DesignTokens.smallSpacing))
                Text(
                    if (expanded) "收起" else "展开",
                    style = MaterialTheme.typography.labelSmall,
                    color = DesignTokens.textSecondary(),
                )
            }
            Text(
                lane.objective,
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.Medium,
                maxLines = if (expanded) Int.MAX_VALUE else 3,
                overflow = TextOverflow.Ellipsis,
            )
            lane.summary?.takeIf { it.isNotEmpty() }?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.bodySmall,
                    color = DesignTokens.textSecondary(),
                    maxLines = if (expanded) Int.MAX_VALUE else 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (expanded) {
                Row(horizontalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing)) {
                    if (laneEventSupport) {
                        TextButton(onClick = onShowDetail, modifier = Modifier.testTag("open-lane-${lane.id}")) {
                            Text("详情")
                        }
                    }
                    if (artifactDownload) {
                        TextButton(onClick = onShowArtifacts, modifier = Modifier.testTag("show-artifacts-${lane.id}")) {
                            Text("产物")
                        }
                    }
                }
            }
        }
    }
}
