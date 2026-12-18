import SwiftUI

/// Equal columns and equal card height within each row. When the available width
/// shrinks (or the text scale grows), preserve card contents by adding a row.
struct AdaptiveCardGrid: SwiftUI.Layout {
    var minColumnWidth: CGFloat
    var preferredColumns: [Int]
    var spacing: CGFloat = 16

    static func columns(width: CGFloat, minimum: CGFloat, spacing: CGFloat, count: Int, preferred: [Int]) -> Int {
        guard count > 0 else { return 1 }
        return preferred.lazy.map { max(1, min($0, count)) }.first {
            CGFloat($0) * minimum + CGFloat($0 - 1) * spacing <= width
        } ?? 1
    }

    private func measurements(width: CGFloat?, subviews: LayoutSubviews) -> (Int, CGFloat, [CGFloat]) {
        let idealColumns = min(subviews.count, preferredColumns.first ?? 1)
        let idealWidth = CGFloat(max(1, idealColumns)) * minColumnWidth + CGFloat(max(0, idealColumns - 1)) * spacing
        let totalWidth = width.flatMap { $0.isFinite ? max(0, $0) : nil } ?? idealWidth
        let cols = Self.columns(width: totalWidth, minimum: minColumnWidth, spacing: spacing,
                                count: subviews.count, preferred: preferredColumns)
        let columnWidth = max(0, (totalWidth - CGFloat(cols - 1) * spacing) / CGFloat(cols))
        var heights: [CGFloat] = []
        for row in stride(from: 0, to: subviews.count, by: cols) {
            heights.append((row..<min(row + cols, subviews.count)).map {
                subviews[$0].sizeThatFits(ProposedViewSize(width: columnWidth, height: nil)).height
            }.max() ?? 0)
        }
        return (cols, columnWidth, heights)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: LayoutSubviews, cache: inout ()) -> CGSize {
        guard !subviews.isEmpty else { return .zero }
        let (cols, width, heights) = measurements(width: proposal.width, subviews: subviews)
        return CGSize(width: width * CGFloat(cols) + spacing * CGFloat(cols - 1),
                      height: heights.reduce(0, +) + spacing * CGFloat(max(0, heights.count - 1)))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: LayoutSubviews, cache: inout ()) {
        let (cols, width, heights) = measurements(width: bounds.width, subviews: subviews)
        var y = bounds.minY
        for (row, height) in heights.enumerated() {
            for column in 0..<cols {
                let index = row * cols + column
                guard index < subviews.count else { break }
                subviews[index].place(at: CGPoint(x: bounds.minX + CGFloat(column) * (width + spacing), y: y),
                                      anchor: .topLeading, proposal: ProposedViewSize(width: width, height: height))
            }
            y += height + spacing
        }
    }
}
