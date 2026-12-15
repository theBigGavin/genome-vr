package com.thebiggavin.genome

import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertNotNull
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class NodeFlowTest {
    @get:Rule
    val compose = createAndroidComposeRule<MainActivity>()

    @Test
    fun timestampFormattingWorksOnAndroidRuntime() {
        org.junit.Assert.assertEquals(
            "12-11 16:29",
            LanePresentation.timestamp(
                "2026-12-11T08:29:40.423565+00:00",
                java.time.ZoneId.of("Asia/Shanghai"),
            ),
        )
    }

    @Test
    fun configuresRealNodeAndReadsStatus() {
        val args = InstrumentationRegistry.getArguments()
        val gateway = args.getString("gateway")
        val frpSecret = args.getString("frpSecret")
        val frpsToken = args.getString("frpsToken")
        assertNotNull(gateway)
        assertNotNull(frpSecret)
        assertNotNull(frpsToken)

        if (compose.onAllNodesWithTag("node-name-field").fetchSemanticsNodes().isEmpty()) {
            compose.onNodeWithTag("settings-button").performClick()
        }
        compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("node-name-field").fetchSemanticsNodes().isNotEmpty()
        }
        fill("node-name-field", "mini1")
        fill("node-id-field", "mini1")
        fill("frps-host-field", "121.9.219.163")
        fill("frps-port-field", "50193")
        fill("server-name-field", "genome-mini1")
        fill("visitor-port-field", "28080")
        fill("gateway-token-field", gateway!!)
        fill("frp-secret-field", frpSecret!!)
        compose.onNodeWithTag("frps-token-field").performScrollTo()
        fill("frps-token-field", frpsToken!!)
        compose.onNodeWithTag("save-node-button").performClick()
        compose.waitUntil(90_000) {
            compose.onAllNodesWithText("STCP · 只读 · 已同步", substring = true)
                .fetchSemanticsNodes().isNotEmpty()
        }
    }

    private fun fill(tag: String, value: String) {
        compose.onNodeWithTag(tag).performTextClearance()
        compose.onNodeWithTag(tag).performTextInput(value)
    }
}
