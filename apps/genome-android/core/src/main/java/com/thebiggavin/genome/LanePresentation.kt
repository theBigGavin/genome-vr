package com.thebiggavin.genome

import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter

enum class LaneStatusKind { SUCCESS, FAILURE, WARNING, ACTIVE }

object LanePresentation {
    @JvmStatic
    fun statusKind(status: String?): LaneStatusKind = when (status?.trim()?.lowercase()) {
        "succeeded", "success", "passed", "completed" -> LaneStatusKind.SUCCESS
        "failed", "failure", "error" -> LaneStatusKind.FAILURE
        "needs_intervention", "blocked", "pending_approval" -> LaneStatusKind.WARNING
        else -> LaneStatusKind.ACTIVE
    }

    @JvmStatic
    @JvmOverloads
    fun timestamp(raw: String, zone: ZoneId = ZoneId.systemDefault()): String = runCatching {
        DateTimeFormatter.ofPattern("MM-dd HH:mm").withZone(zone).format(
            OffsetDateTime.parse(raw, DateTimeFormatter.ISO_OFFSET_DATE_TIME).toInstant()
        )
    }.getOrDefault(raw)
}
