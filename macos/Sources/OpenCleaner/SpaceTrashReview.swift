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

/// The selection has already been shown in Space Lens. Confirm the ready subset
/// without repeating paths or changing which reviewed tokens can be moved.
struct SpaceTrashReviewSheet: View {
    let review: SpaceTrashReview
    let current, checking: Bool
    let cancel: () -> Void
    let recheck: () -> Void
    let confirm: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Review move to Trash").font(.title2.bold()).accessibilityAddTraits(.isHeader)
            Text("Ready to move: \(review.ready.count)").font(.headline)
            if !review.blocked.isEmpty {
                Text("Blocked: \(review.blocked.count)").font(.headline)
                Text("Only ready items will be moved. Blocked items stay where they are.")
                    .foregroundStyle(.dim)
                if let reason = review.blocked.first?.reason {
                    Text(verbatim: tr(reason)).font(.callout).lineLimit(3)
                }
                let permissions = Set(review.blocked.compactMap(\.permission))
                ForEach(MacPermissionArea.allCases.filter { permissions.contains($0) }) { area in
                    MacPermissionButton(area: area, native: true)
                }
            }
            Text("Moving to Trash does not free space until it is emptied.")
                .font(.callout).foregroundStyle(.dim)
            if checking {
                ProgressView().controlSize(.small).accessibilityLabel(Text("Check again"))
            } else if !current {
                Text("The scan or selection changed. Close this review and check again.")
                    .foregroundStyle(.dim)
            }
            HStack {
                if !review.blocked.isEmpty {
                    Button(String(localized: "Check again"), action: recheck).disabled(checking)
                }
                Spacer()
                Button(String(localized: "Cancel"), action: cancel).keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier("space-trash-cancel")
                Button(String(localized: "Move ready items to Trash (\(review.ready.count))"), role: .destructive, action: confirm)
                    .disabled(!current || review.ready.isEmpty)
                    .accessibilityIdentifier("space-trash-confirm")
            }
            .padding(.top, 4)
        }
        .padding(20)
        .frame(width: 500)
        .cleanerPopupSurface()
        .presentationSizing(.fitted)
    }
}
