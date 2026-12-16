package com.thebiggavin.genome

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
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
fun CommandDialog(model: AppViewModel) {
    val state = model.state
    Dialog(onDismissRequest = model::dismissCommand, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(modifier = Modifier.fillMaxSize(), color = DesignTokens.background()) {
            Scaffold(
                containerColor = DesignTokens.background(),
                topBar = {
                    TopAppBar(
                        title = { Text("定向提交任务") },
                        colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                        navigationIcon = {
                            TextButton(
                                onClick = model::dismissCommand,
                                enabled = !state.isSubmitting,
                                modifier = Modifier.testTag("cancel-command-button"),
                            ) { Text("取消") }
                        },
                        actions = {
                            TextButton(
                                onClick = model::submitCommand,
                                enabled = !state.isSubmitting && state.commandDraft?.objective?.isNotBlank() == true,
                                modifier = Modifier.testTag("submit-command-button"),
                            ) { Text("提交") }
                        },
                    )
                },
            ) { insets ->
                Column(
                    modifier = Modifier.fillMaxSize().padding(insets).verticalScroll(rememberScrollState())
                        .padding(DesignTokens.screenPadding),
                    verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
                ) {
                    Text(state.profile?.name ?: "未选择节点", style = MaterialTheme.typography.titleLarge)
                    state.commandDraft?.let {
                        Text(
                            "命令 ID：${it.id}",
                            style = MaterialTheme.typography.labelSmall,
                            color = DesignTokens.textSecondary(),
                            modifier = Modifier.testTag("command-id"),
                        )
                    }
                    OutlinedTextField(
                        value = state.commandDraft?.objective ?: "",
                        onValueChange = model::updateCommandObjective,
                        label = { Text("任务目标") },
                        modifier = Modifier.fillMaxWidth().heightIn(min = 180.dp).testTag("command-objective"),
                        minLines = 6,
                        enabled = !state.isSubmitting,
                    )
                    Text(
                        "提交后仍由节点执行原有路由、规划和确认流程；重试使用同一命令 ID。",
                        style = MaterialTheme.typography.bodySmall,
                        color = DesignTokens.textSecondary(),
                    )
                    state.commandMessage?.let {
                        Text(it, color = DesignTokens.text(), modifier = Modifier.testTag("command-message"))
                    }
                    TextButton(
                        onClick = model::clearCommandDraft,
                        enabled = !state.isSubmitting,
                        modifier = Modifier.testTag("clear-command-button"),
                    ) { Text("清除草稿", color = DesignTokens.error()) }
                }
            }
        }
    }
}
