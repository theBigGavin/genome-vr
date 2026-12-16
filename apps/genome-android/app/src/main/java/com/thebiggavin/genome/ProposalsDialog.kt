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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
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
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ProposalsDialog(model: AppViewModel) {
    val state = model.state
    Dialog(onDismissRequest = model::dismissProposals, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Scaffold(
            containerColor = DesignTokens.background(),
            topBar = {
                TopAppBar(
                    title = { Text("待确认计划") },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                    navigationIcon = {
                        TextButton(onClick = model::dismissProposals, modifier = Modifier.testTag("close-proposals")) { Text("关闭") }
                    },
                    actions = {
                        IconButton(
                            onClick = model::refreshProposals,
                            enabled = !state.isLoadingProposals,
                            modifier = Modifier.testTag("refresh-proposals"),
                        ) { Icon(Icons.Default.Refresh, contentDescription = "刷新计划") }
                    },
                )
            },
        ) { insets ->
            LazyColumn(
                modifier = Modifier.fillMaxSize().padding(insets),
                contentPadding = androidx.compose.foundation.layout.PaddingValues(DesignTokens.screenPadding),
                verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
            ) {
                if (state.proposals.isEmpty() && !state.isLoadingProposals) {
                    item {
                        Text("没有待确认计划", style = MaterialTheme.typography.titleLarge)
                        Text("新任务生成执行计划后，会出现在这里", color = DesignTokens.textSecondary())
                    }
                }
                items(state.proposals, key = { it.id }) { proposal ->
                    Card(
                        shape = RoundedCornerShape(DesignTokens.cardRadius),
                        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
                    ) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(DesignTokens.screenPadding),
                            verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
                        ) {
                            Text(proposal.objective, style = MaterialTheme.typography.titleLarge)
                            Text(
                                if (proposal.action == "continue_lane") "继续已有任务" else "创建新任务",
                                style = MaterialTheme.typography.labelMedium,
                                color = DesignTokens.textSecondary(),
                            )
                            Text(
                                proposal.executionInput,
                                color = DesignTokens.text(),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(max = 360.dp)
                                    .verticalScroll(rememberScrollState()),
                            )
                            Text(
                                "版本 v${proposal.version} · ${proposal.contentHash}",
                                style = MaterialTheme.typography.labelSmall,
                                color = DesignTokens.textSecondary(),
                                maxLines = 2,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing)) {
                                TextButton(
                                    onClick = { model.resolveProposal(proposal, false) },
                                    enabled = state.resolvingProposalID == null && state.commandSubmission,
                                    modifier = Modifier.testTag("reject-proposal-${proposal.id}"),
                                ) { Text("拒绝", color = DesignTokens.error()) }
                                TextButton(
                                    onClick = { model.resolveProposal(proposal, true) },
                                    enabled = state.resolvingProposalID == null && state.commandSubmission,
                                    modifier = Modifier.testTag("approve-proposal-${proposal.id}"),
                                ) { Text("确认执行", color = DesignTokens.accent()) }
                            }
                        }
                    }
                }
                state.proposalMessage?.let { message ->
                    item { Text(message, modifier = Modifier.testTag("proposal-message")) }
                }
            }
        }
    }
}
