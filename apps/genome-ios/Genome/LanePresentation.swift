import Foundation

enum LaneStatusKind {
    case success
    case failure
    case warning
    case active
}

enum LanePresentation {
    static func statusKind(_ status: String?) -> LaneStatusKind {
        switch status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "succeeded", "success", "passed", "completed":
            .success
        case "failed", "failure", "error":
            .failure
        case "needs_intervention", "blocked", "pending_approval":
            .warning
        default:
            .active
        }
    }

    static func statusText(_ status: String?) -> String {
        switch status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "succeeded", "success", "passed", "completed": "已完成"
        case "failed", "failure", "error": "失败"
        case "needs_intervention": "需要处理"
        case "blocked": "等待前置任务"
        case "ready", "pending": "待执行"
        case "running": "执行中"
        default: "进行中"
        }
    }

    static func timestamp(_ raw: String, timeZone: TimeZone = .current) -> String {
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        var date = iso.date(from: raw)
        if date == nil {
            iso.formatOptions = [.withInternetDateTime]
            date = iso.date(from: raw)
        }
        guard let date else { return raw }
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = timeZone
        dateFormatterSetFormat(formatter)
        return formatter.string(from: date)
    }

    private static func dateFormatterSetFormat(_ formatter: DateFormatter) {
        formatter.dateFormat = "MM-dd HH:mm"
    }
}
