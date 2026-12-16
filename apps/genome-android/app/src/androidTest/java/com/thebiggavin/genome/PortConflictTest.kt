package com.thebiggavin.genome

import android.content.Intent
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.net.InetSocketAddress
import java.net.ServerSocket
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class PortConflictTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun occupiedVisitorPortShowsErrorAndRecoversAfterRelease() {
        val server = ServerSocket()
        server.bind(InetSocketAddress("127.0.0.1", 28080))
        val scenario = ActivityScenario.launch<MainActivity>(
            Intent(ApplicationProvider.getApplicationContext(), MainActivity::class.java)
        )
        try {
            compose.waitUntil(45_000) {
                compose.onAllNodesWithText("连接需要处理", substring = true)
                    .fetchSemanticsNodes().isNotEmpty()
            }
            server.close()
            compose.onNodeWithTag("retry-connection-button").performClick()
            compose.waitUntil(90_000) {
                compose.onAllNodesWithText("STCP · 只读 · 已同步", substring = true)
                    .fetchSemanticsNodes().isNotEmpty()
            }
        } finally {
            scenario.close()
            server.close()
        }
    }
}
