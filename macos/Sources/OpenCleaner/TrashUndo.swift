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

    /// A successful reply contains exactly one result for each submitted receipt.
    static func summarize(_ reply: JSON, for items: [Self]) -> (remaining: [Self], restored: Int, failure: String?) {
        let results = reply.results.strings
        guard reply.ok.bool, results.count == items.count else {
            return (items, 0, reply.error.string ?? String(localized: "The engine did not answer."))
        }
        var remaining: [Self] = []
        var failure: String?
        for (item, result) in zip(items, results) where result != "ok" {
            remaining.append(item)
            if failure == nil { failure = result }
        }
        return (remaining, items.count - remaining.count, failure)
    }
}

/// The receipts come from this specific operation, not the newest row in History.
/// Put Back still checks each original/Trash pair and never overwrites the original.
struct TrashUndo: View {
    @State private var remaining: [TrashReceipt]
    @State private var isRestoring = false
    @State private var restored = 0
    @State private var failure: String?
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
            if restored > 0 {
                Text("Items restored: \(restored)").foregroundStyle(.dim)
            }
            if let failure {
                Text(verbatim: failure).foregroundStyle(Color.warn).textSelection(.enabled)
            }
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
        failure = outcome.failure
        if outcome.restored > 0 { onRestore() }
    }
}
