import SwiftUI

// 与 apps/design-tokens.json、Android DesignTokens.kt 保持同源语义。
enum DesignTokens {
    static let smallSpacing: CGFloat = 8
    static let mediumSpacing: CGFloat = 12
    static let rowSpacing: CGFloat = 14
    static let screenPadding: CGFloat = 16
    static let sectionSpacing: CGFloat = 18
    static let metricRadius: CGFloat = 12
    static let rowRadius: CGFloat = 14
    static let cardRadius: CGFloat = 18
    static let statusDot: CGFloat = 10
    static let connectionIcon: CGFloat = 42

    static let accent = Color(light: 0x4F46E5, dark: 0xA5B4FC)
    static let accentSoft = Color(light: 0xE9E7FD, dark: 0x302D55)
    static let background = Color(light: 0xF5F5F7, dark: 0x000000)
    static let surface = Color(light: 0xFFFFFF, dark: 0x1C1C1E)
    static let surfaceSubtle = Color(light: 0xF0F0F4, dark: 0x2C2C2E)
    static let text = Color(light: 0x1D1D1F, dark: 0xF5F5F7)
    static let textSecondary = Color(light: 0x6E6E73, dark: 0xA1A1A6)
    static let success = Color(light: 0x16A34A, dark: 0x4ADE80)
    static let warning = Color(light: 0xD97706, dark: 0xFBBF24)
    static let warningSoft = Color(light: 0xFFF3DF, dark: 0x3B2B12)
    static let error = Color(light: 0xDC2626, dark: 0xF87171)
}

private extension Color {
    init(light: UInt32, dark: UInt32) {
        self.init(uiColor: UIColor { traits in
            traits.userInterfaceStyle == .dark ? UIColor(argb: dark) : UIColor(argb: light)
        })
    }
}

private extension UIColor {
    convenience init(argb: UInt32) {
        self.init(
            red: CGFloat((argb >> 16) & 0xFF) / 255,
            green: CGFloat((argb >> 8) & 0xFF) / 255,
            blue: CGFloat(argb & 0xFF) / 255,
            alpha: 1
        )
    }
}
