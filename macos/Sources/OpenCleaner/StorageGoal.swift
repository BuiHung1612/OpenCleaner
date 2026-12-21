import SwiftUI

/// Only the completed, specifically scoped engine event may be handed to System Junk.
struct StorageGoalPreview {
    let plan: JSON
    let target: Int64
    let estimate: Int64
    let measured: Date
    let rows: [JSON]

    var shortfall: Int64 { max(0, target - estimate) }
    func fresh(at now: Date) -> Bool { (0..<300).contains(now.timeIntervalSince(measured)) }

    init?(_ event: JSON, target: Int64, now: Date = Date()) {
        guard target > 0, event.event.string == "goal_plan", (event.plan.double ?? 0) > 0,
              event.cached.raw != nil, !event.cached.bool, event.cancelled.raw != nil, !event.cancelled.bool,
              let timestamp = event.measured_at.double, timestamp.isFinite,
              let value = event.bytes.double, let bytes = Int64(exactly: value), bytes >= 0
        else { return nil }
        let rules = event.groups.array.flatMap(\.rules.array)
        // Fail closed on partial/blocked/held rows or an engine event without the item list.
        var total: Int64 = 0
        var ids = Set<String>()
        for rule in rules {
            guard let id = rule.id.string, ids.insert(id).inserted, rule.status.string == "ready",
                  !rule.default.bool, rule.kept.double == 0, let size = rule.bytes.double,
                  let n = Int64(exactly: size), n > 0, !rule.paths.array.isEmpty,
                  total <= Int64.max - n else { return nil }
            total += n
        }
        guard total == bytes else { return nil }
        self.plan = event; self.target = target; self.estimate = bytes
        measured = Date(timeIntervalSince1970: timestamp)
        rows = rules.sorted { ($0.bytes.double ?? 0) > ($1.bytes.double ?? 0) }
        guard fresh(at: now) else { return nil }
    }
}

@MainActor @Observable
final class StorageGoalModel {
    var targetText = "10" { didSet { if oldValue != targetText { clear() } } }
    var target: Int64? {
        let digits = targetText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !digits.isEmpty, digits.utf8.allSatisfy({ (48...57).contains($0) }),
              let gb = Int64(digits), (1...1000).contains(gb) else { return nil }
        return gb * 1_000_000_000
    }
    private(set) var preview: StorageGoalPreview?
    private(set) var scanning = false
    private(set) var message: String?
    @ObservationIgnored private var job: Task<Void, Never>?

    func clear() {
        job?.cancel(); job = nil
        scanning = false; preview = nil; message = nil
    }

    // Never run on page appearance, on typing, or as a side effect of opening review.
    @discardableResult
    func find(using run: @escaping ([String: Any]) -> AsyncStream<JSON> = { Engine.run($0, latestOnly: true) })
        -> Task<Void, Never>? {
        clear()
        guard let target else { return nil }
        scanning = true
        let scan = Task {
            var final: StorageGoalPreview?
            for await event in run(["op": "goal_scan", "target_bytes": target]) {
                if Task.isCancelled { return }
                if event.event.string == "goal_plan" { final = StorageGoalPreview(event, target: target) }
            }
            guard !Task.isCancelled else { return }
            preview = final; scanning = false
            if final == nil { message = String(localized: "No complete cache estimate. Check again to retry.") }
        }
        job = scan
        return scan
    }

    /// A new, separate review preserves the window's ordinary Junk scan and its checkboxes.
    func review(at now: Date = Date()) -> JunkModel? {
        guard let p = preview, p.estimate > 0 else { return nil }
        guard p.fresh(at: now) else {
            clear(); message = String(localized: "This estimate expired. Check the caches again.")
            return nil
        }
        let model = JunkModel()
        model.reviewStorageGoal(p)
        return model
    }
}

private struct GoalReview: Identifiable {
    let id = UUID()
    let model: JunkModel
    let tool: Tool
}

struct StorageGoalCard: View {
    @State private var model = StorageGoalModel()
    @State private var sheet: GoalReview?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label("Free up disk space", systemImage: "internaldrive").font(.app(15, weight: .semibold))
            Text("Check rebuildable caches on the volume containing your home folder. Personal files and items needing more access are not suggested.")
                .foregroundStyle(.dim)
            HStack(spacing: 8) {
                Text("Target")
                StorageTargetField(text: $model.targetText)
                Text(verbatim: "GB")
                Spacer()
                if model.scanning {
                    ProgressView().controlSize(.small)
                    Button(String(localized: "Stop")) { model.clear() }
                } else {
                    Button(String(localized: "Check caches")) { model.find() }.disabled(model.target == nil)
                }
            }
            if model.target == nil {
                Text("Enter a whole number from 1 to 1000 GB.").foregroundStyle(Color.warn)
            }
            if let message = model.message { Text(verbatim: message).foregroundStyle(Color.warn) }
            if let p = model.preview {
                Divider()
                if p.rows.isEmpty {
                    Text("No eligible caches with measurable savings were found.")
                } else {
                    Text("Estimated to free: \(bytes(Double(p.estimate)))").font(.app(14, weight: .semibold))
                    ForEach(p.rows, id: \.id.string) { r in
                        VStack(alignment: .leading, spacing: 2) {
                            HStack {
                                Text(verbatim: tr(r.title.string ?? ""))
                                Spacer()
                                Text(verbatim: bytes(r.bytes.double)).monospacedDigit()
                            }
                            Text(verbatim: tr(r.note.string ?? "")).font(.app(12)).foregroundStyle(.dim)
                        }
                    }
                }
                if p.shortfall > 0 { Text("Still short by \(bytes(Double(p.shortfall))).").foregroundStyle(.secondary) }
                if !p.rows.isEmpty, let tool = Tools.all.first(where: { $0.id == "clean" }) {
                    HStack {
                        Text("Nothing is selected or removed. Actual savings can change.").foregroundStyle(.dim)
                        Spacer()
                        Button(String(localized: "Review these caches…")) {
                            if let junk = model.review() { sheet = GoalReview(model: junk, tool: tool) }
                        }
                    }
                }
            }
        }
        .font(.app(13)).padding(20).glassPanel()
        .onDisappear { model.clear() }
        .sheet(item: $sheet, onDismiss: { model.clear() }) { route in
            StorageGoalReviewSheet(tool: route.tool, model: route.model) { sheet = nil }
        }
    }
}

/// This is the review page before a final confirmation. Nested confirmation
/// inherits the System Junk palette, not the underlying Dashboard palette.
struct StorageGoalReviewSheet: View {
    let tool: Tool
    let model: JunkModel
    let close: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Storage goal · System Junk").font(.app(15, weight: .semibold))
                Spacer()
                Button(String(localized: "Close"), action: close)
                    .keyboardShortcut(.cancelAction).disabled(model.phase == .cleaning)
            }
            .padding(.horizontal, 22).padding(.vertical, 14)
            JunkPage(tool: tool, model: model, goalOnly: true)
                .cleanerGradientSurface(Module.tool(tool.id).palette)
                .clipped()
        }
        .frame(minWidth: 600, minHeight: 490)
        .environment(\.popupPalette, Module.tool(tool.id).palette)
        .cleanerPopupSurface()
        .interactiveDismissDisabled(model.phase == .cleaning)
    }
}


/// Native field interaction on an explicit, opaque foreground/background pair, independent
/// of the light controls and white foreground inherited from the Dashboard.
struct StorageTargetField: View {
    @Binding var text: String
    @FocusState private var focused: Bool
    @Environment(\.colorSchemeContrast) private var contrast

    enum Palette {
        static let fill = "#F8FAFC"
        static let text = "#0F172A"
        static let hint = "#475569"
        static let accent = "#1D4ED8"
        static let border = "#64748B"
        static let focus = "#93C5FD"
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 6)
        TextField("GB", text: $text, prompt: Text(verbatim: "GB").foregroundStyle(Color(hex: Palette.hint)))
            .textFieldStyle(.plain)
            .multilineTextAlignment(.trailing)
            .monospacedDigit()
            .foregroundStyle(Color(hex: Palette.text))
            .tint(Color(hex: Palette.accent))
            .environment(\.colorScheme, .light)
            .focused($focused)
            .padding(.horizontal, 9)
            .padding(.vertical, 5)
            .frame(width: 72 * max(1, TextScale.shared.value))
            .background(Color(hex: Palette.fill), in: shape)
            .overlay {
                shape.strokeBorder(Color(hex: focused ? Palette.accent : (contrast == .increased ? Palette.text : Palette.border)),
                                   lineWidth: focused || contrast == .increased ? 2 : 1)
                    .allowsHitTesting(false)
            }
            .overlay {
                if focused {
                    shape.inset(by: -3)
                        .stroke(Color(hex: Palette.focus), lineWidth: 2)
                        .allowsHitTesting(false)
                }
            }
            .accessibilityLabel(String(localized: "Storage goal in gigabytes"))
    }
}
