package com.thebiggavin.genome

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ArtifactsDialog(model: AppViewModel) {
    val state = model.state
    Dialog(onDismissRequest = model::dismissArtifacts, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Scaffold(
            containerColor = DesignTokens.background(),
            topBar = {
                TopAppBar(
                    title = { Text("验收产物") },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                    navigationIcon = {
                        TextButton(onClick = model::dismissArtifacts, modifier = Modifier.testTag("close-artifacts")) { Text("关闭") }
                    },
                    actions = {
                        IconButton(
                            onClick = model::refreshArtifacts,
                            enabled = !state.isLoadingArtifacts,
                            modifier = Modifier.testTag("refresh-artifacts"),
                        ) { Icon(Icons.Default.Refresh, contentDescription = "刷新产物") }
                    },
                )
            },
        ) { insets ->
            LazyColumn(
                modifier = Modifier.fillMaxSize().padding(insets),
                contentPadding = androidx.compose.foundation.layout.PaddingValues(DesignTokens.screenPadding),
                verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
            ) {
                if (state.artifacts.isEmpty() && !state.isLoadingArtifacts) {
                    item {
                        Text("没有可下载产物", style = MaterialTheme.typography.titleLarge)
                        Text("仅显示验收成功且绑定当前工作区文件的记录", color = DesignTokens.textSecondary())
                    }
                }
                items(state.artifacts, key = { it.id }) { artifact ->
                    Card(
                        shape = RoundedCornerShape(DesignTokens.cardRadius),
                        colors = CardDefaults.cardColors(containerColor = DesignTokens.surface()),
                    ) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(DesignTokens.screenPadding),
                            verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
                        ) {
                            Text(
                                artifact.artifactLocation,
                                style = MaterialTheme.typography.titleLarge,
                                modifier = Modifier.testTag("artifact-name-${artifact.id}"),
                            )
                            Text(artifact.description, color = DesignTokens.textSecondary())
                            Text(artifact.contentHash, style = MaterialTheme.typography.labelSmall, color = DesignTokens.textSecondary())
                            Button(
                                onClick = { model.downloadArtifact(artifact) },
                                enabled = !state.downloadingArtifacts.contains(artifact.id),
                                modifier = Modifier.testTag("download-artifact-${artifact.id}"),
                            ) {
                                if (state.downloadingArtifacts.contains(artifact.id)) {
                                    CircularProgressIndicator()
                                } else {
                                    Text("校验并下载")
                                }
                            }
                            state.artifactResults[artifact.id]?.let { result ->
                                Text(result, color = DesignTokens.text(), modifier = Modifier.testTag("artifact-message-${artifact.id}"))
                            }
                        }
                    }
                }
                state.artifactMessage?.let { message ->
                    item { Text(message, modifier = Modifier.testTag("artifact-message")) }
                }
            }
        }
    }
}
