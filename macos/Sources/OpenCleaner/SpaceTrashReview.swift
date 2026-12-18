import SwiftUI

/// One immutable consent boundary. The ready/blocked lists must account for every selected
/// path and its original scan token exactly once. Missing or malformed replies never enable a move.
struct SpaceTrashReview: Identifiable {
    struct Row: Identifiable {
        let entry: SpaceEntry
        let token: String
        let measuredBytes: UInt64
        let reason: String?
        let permission: MacPermissionArea?
        var id: String { entry.path }
    }

    private struct Reply: Decodable {
        struct Item: Decodable {
            let path, trash_token: String
            let ready: Bool
            let reason, permission_area: String?
        }
        let ok: Bool
        let items: [Item]
    }

    let id = UUID()
    let generation: UUID
    let selection: [String: String]
    let ready, blocked: [Row]
    let readyBytes, blockedBytes: UInt64

    init?(reply: JSON, generation: UUID, selection: [String: String], entries: [SpaceEntry]) {
        guard !selection.isEmpty, let data = reply.encodedData,
              let result = try? JSONDecoder().decode(Reply.self, from: data),
              result.ok, result.items.count == selection.count else { return nil }

        var byPath: [String: SpaceEntry] = [:]
        for entry in entries where selection[entry.path] != nil {
            guard entry.selectable, !entry.inert, selection[entry.path] == entry.trashToken,
                  byPath.updateValue(entry, forKey: entry.path) == nil else { return nil }
        }
        guard byPath.count == selection.count else { return nil }

        var ready: [Row] = [], blocked: [Row] = []
        var readyBytes: UInt64 = 0, blockedBytes: UInt64 = 0
        for item in result.items {
            guard let entry = byPath.removeValue(forKey: item.path),
                  entry.path.utf8.elementsEqual(item.path.utf8),
                  entry.trashToken == item.trash_token, let size = entry.measuredBytes else { return nil }
            let row = Row(entry: entry, token: item.trash_token, measuredBytes: size, reason: item.reason,
                          permission: item.permission_area.flatMap(MacPermissionArea.init(rawValue:)))
            if item.ready {
                guard item.reason == nil, item.permission_area == nil else { return nil }
                let sum = readyBytes.addingReportingOverflow(size)
                guard !sum.overflow else { return nil }
                readyBytes = sum.partialValue
                ready.append(row)
            } else {
                guard let reason = item.reason, !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
                let sum = blockedBytes.addingReportingOverflow(size)
                guard !sum.overflow else { return nil }
                blockedBytes = sum.partialValue
                blocked.append(row)
            }
        }
        self.generation = generation
        self.selection = selection
        self.ready = ready
        self.blocked = blocked
        self.readyBytes = readyBytes
        self.blockedBytes = blockedBytes
    }
}

struct SpaceTrashReviewSheet: View {
    let review: SpaceTrashReview
    let current, checking: Bool
    let cancel: () -> Void
    let recheck: () -> Void
    let confirm: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Review move to Trash").font(.title2.bold())
            Text("Only ready items will be moved. Blocked items stay where they are.")
                .foregroundStyle(.secondary)
            Text("Moving to Trash does not free space until it is emptied.")
                .font(.callout).foregroundStyle(.secondary)
            Divider()
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 8) {
                    section(String(localized: "Ready to move: \(review.ready.count)"), rows: review.ready, measured: review.readyBytes)
                    Divider().padding(.vertical, 6)
                    section(String(localized: "Blocked: \(review.blocked.count)"), rows: review.blocked, measured: review.blockedBytes)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            if checking {
                ProgressView().controlSize(.small).accessibilityLabel(Text("Check again"))
            } else if !current {
                Text("The scan or selection changed. Close this review and check again.")
                    .foregroundStyle(.secondary)
            }
            Divider()
            HStack {
                Button(String(localized: "Cancel"), action: cancel).keyboardShortcut(.cancelAction)
                if !review.blocked.isEmpty {
                    Button(String(localized: "Check again"), action: recheck).disabled(checking)
                }
                Spacer()
                Button(String(localized: "Move ready items to Trash (\(review.ready.count))"), role: .destructive, action: confirm)
                    .disabled(!current || review.ready.isEmpty)
            }
        }
        .padding(20)
        .frame(width: 540, height: 430)
    }

    private static let measuredFormatter: ByteCountFormatter = {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        formatter.allowsNonnumericFormatting = false
        formatter.includesActualByteCount = true
        return formatter
    }()

    private func measuredSize(_ size: UInt64) -> String {
        guard let signed = Int64(exactly: size), size >= 1_000 else {
            return size == 1 ? String(localized: "1 byte") : String(localized: "\(size.formatted()) bytes")
        }
        return Self.measuredFormatter.string(fromByteCount: signed)
    }

    @ViewBuilder private func section(_ title: String, rows: [SpaceTrashReview.Row], measured: UInt64) -> some View {
        HStack {
            Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
            Spacer()
            Text("Measured: \(measuredSize(measured))").font(.subheadline).monospacedDigit()
        }
        if rows.contains(where: { $0.entry.scanStatus == "partial" || $0.entry.denied }) {
            Text("Some folders were only partly measured. Their size may be larger.")
                .font(.caption).foregroundStyle(.secondary)
        }
        ForEach(rows) { row in
            VStack(alignment: .leading, spacing: 3) {
                HStack {
                    Text(verbatim: row.entry.name).font(.body.weight(.medium))
                    Spacer()
                    Text("\(row.measuredBytes.formatted()) bytes").font(.caption).monospacedDigit()
                }
                Text(verbatim: row.entry.path).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                if let reason = row.reason {
                    Text(verbatim: tr(reason)).font(.callout).fixedSize(horizontal: false, vertical: true)
                }
                if let scope = row.permission { MacPermissionButton(area: scope) }
            }
            .padding(.vertical, 3)
        }
    }
}
