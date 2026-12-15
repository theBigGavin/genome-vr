package com.thebiggavin.genome

import java.time.ZoneId
import org.junit.Assert.assertEquals
import org.junit.Test

class LanePresentationTest {
    @Test
    fun statusUsesSharedSemanticKinds() {
        assertEquals(LaneStatusKind.SUCCESS, LanePresentation.statusKind("succeeded"))
        assertEquals(LaneStatusKind.FAILURE, LanePresentation.statusKind("FAILED"))
        assertEquals(LaneStatusKind.WARNING, LanePresentation.statusKind("needs_intervention"))
        assertEquals(LaneStatusKind.ACTIVE, LanePresentation.statusKind("running"))
        assertEquals(LaneStatusKind.ACTIVE, LanePresentation.statusKind(null))
    }

    @Test
    fun timestampUsesShortLocalFormWithoutLosingInvalidInput() {
        assertEquals(
            "12-11 16:29",
            LanePresentation.timestamp("2026-12-11T08:29:40.423565+00:00", ZoneId.of("Asia/Shanghai")),
        )
        assertEquals("not-a-time", LanePresentation.timestamp("not-a-time"))
    }
}
