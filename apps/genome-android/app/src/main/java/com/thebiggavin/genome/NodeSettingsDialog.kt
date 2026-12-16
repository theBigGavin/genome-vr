package com.thebiggavin.genome

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NodeSettingsDialog(model: AppViewModel) {
    val initial = model.state.editingProfile ?: NodeProfile.initial
    var id by remember { mutableStateOf(initial.id) }
    var name by remember { mutableStateOf(initial.name) }
    var frpsHost by remember { mutableStateOf(initial.frpsHost) }
    var frpsPort by remember { mutableStateOf(initial.frpsPort.toString()) }
    var serverName by remember { mutableStateOf(initial.serverName) }
    var visitorPort by remember { mutableStateOf(initial.visitorPort.toString()) }
    var gatewayToken by remember { mutableStateOf("") }
    var frpSecret by remember { mutableStateOf("") }
    var frpsToken by remember { mutableStateOf("") }
    val valid = id.isNotBlank() && name.isNotBlank() && frpsHost.isNotBlank() && serverName.isNotBlank() &&
        frpsPort.toIntOrNull() in 1..65535 && visitorPort.toIntOrNull() in 1..65535

    Dialog(onDismissRequest = model::dismissSettings, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(modifier = Modifier.fillMaxSize(), color = DesignTokens.background()) {
            Scaffold(
                containerColor = DesignTokens.background(),
                topBar = {
                    TopAppBar(
                        title = { Text("节点设置") },
                        colors = TopAppBarDefaults.topAppBarColors(containerColor = DesignTokens.background()),
                        navigationIcon = {
                            TextButton(onClick = model::dismissSettings, modifier = Modifier.testTag("cancel-settings-button")) {
                                Text("取消")
                            }
                        },
                        actions = {
                            TextButton(
                                enabled = valid && !model.state.isConnecting,
                                onClick = {
                                    model.saveProfile(
                                        NodeProfile(
                                            id.trim(), name.trim(), frpsHost.trim(), frpsPort.toInt(),
                                            serverName.trim(), visitorPort.toInt(),
                                        ),
                                        gatewayToken, frpSecret, frpsToken,
                                    )
                                },
                                modifier = Modifier.testTag("save-node-button"),
                            ) { Text("保存并连接") }
                        },
                    )
                },
            ) { insets ->
                Column(
                    modifier = Modifier.fillMaxSize().padding(insets).verticalScroll(rememberScrollState()).padding(DesignTokens.screenPadding),
                    verticalArrangement = Arrangement.spacedBy(DesignTokens.mediumSpacing),
                ) {
                    Text("节点", style = MaterialTheme.typography.titleMedium, color = DesignTokens.accent())
                    Field(name, { name = it }, "名称", "node-name-field")
                    Field(id, { id = it }, "节点 ID", "node-id-field")
                    Text("frps 与 STCP visitor", style = MaterialTheme.typography.titleMedium, color = DesignTokens.accent())
                    Field(frpsHost, { frpsHost = it }, "frps 地址", "frps-host-field", KeyboardType.Uri)
                    Field(frpsPort, { frpsPort = it }, "frps 端口", "frps-port-field", KeyboardType.Number)
                    Field(serverName, { serverName = it }, "serverName", "server-name-field")
                    Field(visitorPort, { visitorPort = it }, "手机本机 visitor 端口", "visitor-port-field", KeyboardType.Number)
                    Text("visitor 只绑定 127.0.0.1，不开放局域网端口。", style = MaterialTheme.typography.bodySmall, color = DesignTokens.textSecondary())
                    Text("独立凭据", style = MaterialTheme.typography.titleMedium, color = DesignTokens.accent())
                    Field(gatewayToken, { gatewayToken = it }, "网关 token（留空则保留已有）", "gateway-token-field", secret = true)
                    Field(frpSecret, { frpSecret = it }, "frp secretKey（留空则保留已有）", "frp-secret-field", secret = true)
                    Field(frpsToken, { frpsToken = it }, "frps 认证 token（可选，留空则保留已有）", "frps-token-field", secret = true)
                    Text(
                        "这些凭据分别使用 Android Keystore 加密保存，不写入节点配置或预览数据。frps token 仅在服务端启用认证时填写。",
                        style = MaterialTheme.typography.bodySmall,
                        color = DesignTokens.textSecondary(),
                    )
                    model.state.connectionError?.let {
                        Text(it, color = DesignTokens.error(), modifier = Modifier.testTag("settings-error"))
                    }
                }
            }
        }
    }
}

@Composable
private fun Field(
    value: String,
    onChange: (String) -> Unit,
    label: String,
    identifier: String,
    keyboardType: KeyboardType = KeyboardType.Text,
    secret: Boolean = false,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        label = { Text(label) },
        modifier = Modifier.fillMaxWidth().testTag(identifier),
        singleLine = true,
        keyboardOptions = KeyboardOptions(keyboardType = if (secret) KeyboardType.Password else keyboardType),
        visualTransformation = if (secret) PasswordVisualTransformation() else androidx.compose.ui.text.input.VisualTransformation.None,
    )
}
