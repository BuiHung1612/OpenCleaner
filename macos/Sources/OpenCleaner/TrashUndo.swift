import SwiftUI

struct TrashReceipt: Hashable {
    let from: String
    let to: String

    static func parse(_ json: JSON) -> [Self] {
        var seen = Set<Self>()
        return json.array.compactMap { row in
            guard let from = row.from.string, !from.isEmpty,
                  let to = row.to.string, !to.isEmpty else { return nil }
            let item = Self(from: from, to: to)
            return seen.insert(item).inserted ? item : nil
        }
    }

    struct Report {
        let remaining: [TrashReceipt]
        let restored: Int
        let errors: [String]
        var failure: String? { errors.first }
        var detailedErrors: [String] {
            guard remaining.count == errors.count else { return errors }
            return zip(remaining, errors).map {
                "\(($0.from as NSString).abbreviatingWithTildeInPath): \($1)"
            }
        }
    }

    /// A successful reply contains exactly one result for each submitted receipt.
    static func summarize(_ reply: JSON, for items: [Self]) -> Report {
        let results = reply.results.strings
        guard reply.ok.bool, results.count == items.count else {
            return Report(remaining: items, restored: 0,
                          errors: [reply.error.string ?? String(localized: "The engine did not answer.")])
        }
        var remaining: [Self] = []
        var errors: [String] = []
        for (item, result) in zip(items, results) where result != "ok" {
            remaining.append(item)
            errors.append(result)
        }
        return Report(remaining: remaining, restored: items.count - remaining.count, errors: errors)
    }
}

struct RestoreFeedback: View {
    let restored: Int
    let errors: [String]

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if restored > 0 {
                Text("Items restored: \(restored)").foregroundStyle(.dim)
            }
            if !errors.isEmpty {
                DisclosureGroup(String(localized: "Restoration problems (\(errors.count))")) {
                    ForEach(Array(errors.enumerated()), id: \.offset) { _, error in
                        Text(verbatim: error).foregroundStyle(Color.warn).textSelection(.enabled)
                    }
                }
            }
        }
        .accessibilityElement(children: .contain)
    }
}

/// The receipts come from this specific operation, not the newest row in History.
/// Put Back still checks each original/Trash pair and never overwrites the original.
struct TrashUndo: View {
    @State private var remaining: [TrashReceipt]
    @State private var isRestoring = false
    @State private var restored = 0
    @State private var failures: [String] = []
    var onRestore: () -> Void = {}

    init(_ items: [TrashReceipt], onRestore: @escaping () -> Void = {}) {
        _remaining = State(initialValue: items)
        self.onRestore = onRestore
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                if !remaining.isEmpty {
                    Button(String(localized: "Undo (\(remaining.count))")) { Task { await putBack() } }
                        .buttonStyle(.pill)
                        .disabled(isRestoring)
                }
                Button(String(localized: "Open Trash"), action: openTrash).buttonStyle(.pill)
            }
            if isRestoring { Text("Restoring…").foregroundStyle(.dim) }
            RestoreFeedback(restored: restored, errors: failures)
        }
        .font(.app(13))
    }

    private func putBack() async {
        guard !isRestoring, !remaining.isEmpty else { return }
        isRestoring = true
        defer { isRestoring = false }
        let items = remaining
        let request = items.map { ["from": $0.from, "to": $0.to] }
        let reply = await Engine.ask(["op": "put_back", "items": request])
        let outcome = TrashReceipt.summarize(reply, for: items)
        remaining = outcome.remaining
        restored += outcome.restored
        failures = outcome.detailedErrors
        if outcome.restored > 0 { onRestore() }
    }
}
