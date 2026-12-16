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
    fun statusText(status: String?): String = when (status?.trim()?.lowercase()) {
        "succeeded", "success", "passed", "completed" -> "已完成"
        "failed", "failure", "error" -> "失败"
        "needs_intervention" -> "需要处理"
        "blocked" -> "等待前置任务"
        "ready", "pending" -> "待执行"
        "running" -> "执行中"
        else -> "进行中"
    }

    @JvmStatic
    @JvmOverloads
    fun timestamp(raw: String, zone: ZoneId = ZoneId.systemDefault()): String = runCatching {
        DateTimeFormatter.ofPattern("MM-dd HH:mm").withZone(zone).format(
            OffsetDateTime.parse(raw, DateTimeFormatter.ISO_OFFSET_DATE_TIME).toInstant()
        )
    }.getOrDefault(raw)
}
