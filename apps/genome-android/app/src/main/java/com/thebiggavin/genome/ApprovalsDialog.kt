package com.thebiggavin.genome

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ApprovalsDialog(model: AppViewModel) {
    val state = model.state
    Dialog(onDismissRequest = model::dismissApprovals, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Scaffold(
            containerColor = DesignTokens.background(),
            topBar = {
                TopAppBar(
                    title = { Text("远程审批") },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                    navigationIcon = {
                        TextButton(onClick = model::dismissApprovals, modifier = Modifier.testTag("close-approvals")) { Text("关闭") }
                    },
                    actions = {
                        IconButton(
                            onClick = model::refreshApprovals,
                            enabled = !state.isLoadingApprovals,
                            modifier = Modifier.testTag("refresh-approvals"),
                        ) { Icon(Icons.Default.Refresh, contentDescription = "刷新审批") }
                    },
                )
            },
        ) { insets ->
            LazyColumn(
                modifier = Modifier.fillMaxSize().padding(insets),
                contentPadding = androidx.compose.foundation.layout.PaddingValues(DesignTokens.screenPadding),
                verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
            ) {
                if (state.approvals.isEmpty() && !state.isLoadingApprovals) {
                    item {
                        Text("没有待审批请求", style = MaterialTheme.typography.titleLarge)
                        Text("节点当前没有等待中的工具审批", color = DesignTokens.textSecondary())
                    }
                }
                items(state.approvals, key = { it.id }) { approval ->
                    Card(
                        shape = RoundedCornerShape(DesignTokens.cardRadius),
                        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
                    ) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(DesignTokens.screenPadding),
                            verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
                        ) {
                            Text(approval.kind, style = MaterialTheme.typography.titleLarge)
                            Text(
                                "请求 ID：${approval.id}",
                                style = MaterialTheme.typography.labelSmall,
                                color = DesignTokens.textSecondary(),
                            )
                            Text(
                                "内容哈希：${approval.contentHash}",
                                style = MaterialTheme.typography.labelSmall,
                                color = DesignTokens.textSecondary(),
                                maxLines = 2,
                            )
                            Text(approval.detail, color = DesignTokens.text())
                            Row(horizontalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing)) {
                                TextButton(
                                    onClick = { model.resolveApproval(approval, false) },
                                    enabled = !state.isLoadingApprovals,
                                    modifier = Modifier.testTag("reject-${approval.id}"),
                                ) { Text("拒绝", color = DesignTokens.error()) }
                                TextButton(
                                    onClick = { model.resolveApproval(approval, true) },
                                    enabled = !state.isLoadingApprovals,
                                    modifier = Modifier.testTag("approve-${approval.id}"),
                                ) { Text("批准", color = DesignTokens.accent()) }
                            }
                        }
                    }
                }
                state.approvalMessage?.let { message ->
                    item { Text(message, modifier = Modifier.testTag("approval-message")) }
                }
            }
        }
    }
}
