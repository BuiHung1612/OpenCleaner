import AppKit
import SwiftUI
import Testing
@testable import OpenCleaner

private func luminance(_ hex: String) -> Double {
    let value = UInt32(hex.dropFirst(), radix: 16)!
    let channels = [16, 8, 0].map { Double((value >> $0) & 255) / 255 }
    let linear = channels.map { $0 <= 0.04045 ? $0 / 12.92 : pow(($0 + 0.055) / 1.055, 2.4) }
    return linear[0] * 0.2126 + linear[1] * 0.7152 + linear[2] * 0.0722
}

private func ratio(_ a: String, _ b: String) -> Double {
    let x = luminance(a); let y = luminance(b)
    return (max(x, y) + 0.05) / (min(x, y) + 0.05)
}

@Test func targetFieldUsesAccessibleTextAndOutlinePairs() {
    let palette = StorageTargetField.Palette.self
    #expect(ratio(palette.text, palette.fill) >= 4.5)
    #expect(ratio(palette.hint, palette.fill) >= 4.5)
    #expect(ratio(palette.border, palette.fill) >= 3.0)
    #expect(ratio(palette.accent, palette.fill) >= 3.0)
    // Representative nearby backdrop from the reported Dashboard screenshot.
    #expect(ratio(palette.focus, "#1E1E56") >= 3.0)
}

@Test func adaptiveCardsWrapAtNarrowWidthsAndLargerText() {
    #expect(AdaptiveCardGrid.columns(width: 730, minimum: 202, spacing: 16, count: 4, preferred: [4, 3, 2, 1]) == 3)
    #expect(AdaptiveCardGrid.columns(width: 690, minimum: 202 * 1.3, spacing: 16, count: 4, preferred: [4, 3, 2, 1]) == 2)
    #expect(AdaptiveCardGrid.columns(width: 850, minimum: 186, spacing: 16, count: 4, preferred: [4, 2, 1]) == 4)
    #expect(AdaptiveCardGrid.columns(width: 700, minimum: 186 * 1.3, spacing: 16, count: 4, preferred: [4, 2, 1]) == 2)
    #expect(AdaptiveCardGrid.columns(width: 310, minimum: 200, spacing: 16, count: 5, preferred: [5, 3, 2, 1]) == 1)
}
