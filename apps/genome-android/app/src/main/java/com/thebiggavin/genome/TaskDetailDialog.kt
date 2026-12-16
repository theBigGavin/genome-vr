package com.thebiggavin.genome

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TaskDetailDialog(model: AppViewModel) {
    val state = model.state
    Dialog(onDismissRequest = model::dismissTaskDetail, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Scaffold(
            containerColor = DesignTokens.background(),
            topBar = {
                TopAppBar(
                    title = { Text("任务详情") },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                    navigationIcon = {
                        TextButton(onClick = model::dismissTaskDetail, modifier = Modifier.testTag("close-lane-detail")) { Text("关闭") }
                    },
                    actions = {
                        IconButton(
                            onClick = model::refreshLaneEvents,
                            enabled = !state.isLoadingLaneEvents,
                            modifier = Modifier.testTag("refresh-lane-events"),
                        ) { Icon(Icons.Default.Refresh, contentDescription = "刷新执行记录") }
                    },
                )
            },
            bottomBar = {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(DesignTokens.screenPadding),
                    verticalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing),
                ) {
                    state.laneDetailMessage?.let {
                        Text(it, color = DesignTokens.text(), modifier = Modifier.testTag("task-detail-message"))
                    }
                    state.lastFollowUpCommandID?.let {
                        Text(it, style = MaterialTheme.typography.labelSmall, color = DesignTokens.textSecondary(), modifier = Modifier.testTag("follow-up-command-id"))
                    }
                    OutlinedTextField(
                        value = state.followUpDraft,
                        onValueChange = model::updateFollowUp,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 72.dp, max = 120.dp).testTag("follow-up-input"),
                        placeholder = { Text("补充要求或继续追问") },
                    )
                    Button(
                        onClick = model::sendFollowUp,
                        enabled = state.laneContinueSupport && !state.isSendingFollowUp,
                        modifier = Modifier.testTag("send-follow-up"),
                    ) { Text(if (state.isSendingFollowUp) "正在提交…" else "提交补充要求") }
                }
            },
        ) { insets ->
            LazyColumn(
                modifier = Modifier.fillMaxSize().padding(insets),
                contentPadding = androidx.compose.foundation.layout.PaddingValues(DesignTokens.screenPadding),
                verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
            ) {
                state.detailLane?.let { lane ->
                    item {
                        Text(lane.objective, style = MaterialTheme.typography.titleLarge, modifier = Modifier.testTag("lane-detail-title"))
                    }
                }
                items(state.laneEvents, key = { "lane-event-${it.seq}" }) { event ->
                    Card(
                        modifier = Modifier.testTag("lane-event-${event.seq}"),
                        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
                    ) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(DesignTokens.rowSpacing),
                            verticalArrangement = Arrangement.spacedBy(DesignTokens.smallSpacing),
                        ) {
                            Row {
                                Text(roleName(event.role), style = MaterialTheme.typography.labelLarge, color = DesignTokens.accent())
                                Text(" #${event.seq}", style = MaterialTheme.typography.labelSmall, color = DesignTokens.textSecondary())
                            }
                            if (event.contentPreview.isNotEmpty()) Text(event.contentPreview, color = DesignTokens.text())
                            if (event.toolCallCount > 0) {
                                Text("包含 ${event.toolCallCount} 次工具调用", style = MaterialTheme.typography.labelSmall, color = DesignTokens.textSecondary())
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun roleName(role: String): String = when (role) {
    "user" -> "我"
    "assistant" -> "Genome"
    "tool" -> "工具结果"
    else -> role
}
