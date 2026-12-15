package com.thebiggavin.genome

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp

object DesignTokens {
    val smallSpacing = 8.dp
    val mediumSpacing = 12.dp
    val rowSpacing = 14.dp
    val screenPadding = 16.dp
    val sectionSpacing = 18.dp
    val metricRadius = 12.dp
    val rowRadius = 14.dp
    val cardRadius = 18.dp
    val statusDot = 10.dp
    val connectionIcon = 42.dp

    @Composable fun accent() = themed(0xFF4F46E5, 0xFFA5B4FC)
    @Composable fun accentSoft() = themed(0xFFE9E7FD, 0xFF302D55)
    @Composable fun background() = themed(0xFFF5F5F7, 0xFF000000)
    @Composable fun surface() = themed(0xFFFFFFFF, 0xFF1C1C1E)
    @Composable fun surfaceSubtle() = themed(0xFFF0F0F4, 0xFF2C2C2E)
    @Composable fun text() = themed(0xFF1D1D1F, 0xFFF5F5F7)
    @Composable fun textSecondary() = themed(0xFF6E6E73, 0xFFA1A1A6)
    @Composable fun success() = themed(0xFF16A34A, 0xFF4ADE80)
    @Composable fun warning() = themed(0xFFD97706, 0xFFFBBF24)
    @Composable fun warningSoft() = themed(0xFFFFF3DF, 0xFF3B2B12)
    @Composable fun error() = themed(0xFFDC2626, 0xFFF87171)

    @Composable
    private fun themed(light: Long, dark: Long): Color =
        Color(if (isSystemInDarkTheme()) dark else light)
}

@Composable
fun GenomeTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = if (isSystemInDarkTheme()) darkColorScheme(
            primary = DesignTokens.accent(),
            background = DesignTokens.background(),
            surface = DesignTokens.surface(),
            onPrimary = Color(0xFF111111),
            onBackground = DesignTokens.text(),
            onSurface = DesignTokens.text(),
            onSurfaceVariant = DesignTokens.textSecondary(),
            error = DesignTokens.error(),
        ) else lightColorScheme(
            primary = DesignTokens.accent(),
            background = DesignTokens.background(),
            surface = DesignTokens.surface(),
            onPrimary = Color.White,
            onBackground = DesignTokens.text(),
            onSurface = DesignTokens.text(),
            onSurfaceVariant = DesignTokens.textSecondary(),
            error = DesignTokens.error(),
        ),
        content = content,
    )
}
