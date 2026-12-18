import SwiftUI

/// Labels and engine requests use the same immutable review. Never rebuild a destructive
/// request inside the async task from live checkbox, filter or disclosure state.
struct JunkApproval: Equatable, Identifiable {
    var id: Int { plan }
    let plan: Int
    let rules: [String]
    let skip: [String]
    let parts: [String: [String]]
    let targets: [String]
    var count: Int { targets.count }
    let bytes: Double

    var request: [String: Any] { ["op": "clean", "plan": plan, "rules": rules, "skip": skip, "parts": parts] }
}

struct PicksApproval: Equatable, Identifiable {
    var id: Int { plan }
    let plan: Int
    let indexes: [Int]
    let targets: [String]
    let parts: [String: [String]]
    let bytes: Double
    let allCopies: Int

    var request: [String: Any] { ["op": "remove", "plan": plan, "items": indexes, "parts": parts] }
}

struct JunkChoices {
    var plan: Double?
    var query = ""
    var group: String?
    var visible = 0
    var checkedVisible = 0
    var risky = 0
    var hidden = 0
    // Other groups are kept for later when a single group, e.g. Developer Tools, is in scope.
    // Showing selected rows must not widen what can be cleaned.
    var outsideGroup = 0
    var bytes: Double = 0

    var checked: Int { checkedVisible + hidden }
    var allOn: Bool { visible > 0 && visible == checkedVisible }
}

extension JunkModel {
    /// Rule-title matches expose all its items; path matches expose only those roots.
    func matchingItems(_ rule: JSON) -> [(path: String, bytes: Double)] {
        let rows = items(rule)
        return filter.matches(tr(rule.title.string ?? "")) ? rows : rows.filter { filter.matches($0.path) }
    }

    func choices() -> JunkChoices {
        var choice = JunkChoices(plan: plan.plan.double, query: filter.query, group: onlyGroup)
        guard phase == .review else { return choice }
        for group in groups {
            let inScope = onlyGroup == nil || group.id.string == onlyGroup
            for rule in group.rules.array where rule.status.string == "ready" {
                let rows = items(rule)
                guard let id = rule.id.string, !rows.isEmpty, rule.items.double == Double(rows.count) else { continue }
                let selectedRule = selected.contains(id)
                if !inScope {
                    if selectedRule { choice.outsideGroup += rows.lazy.filter { !self.excluded.contains($0.path) }.count }
                    continue
                }
                let matchesTitle = filter.matches(tr(rule.title.string ?? ""))
                for row in rows {
                    let on = selectedRule && !excluded.contains(row.path)
                    if on { choice.bytes += parts.bytes(row.path, whole: row.bytes) }
                    if matchesTitle || filter.matches(row.path) {
                        choice.visible += 1
                        if on { choice.checkedVisible += 1 } else if !rule.default.bool { choice.risky += 1 }
                    } else if on {
                        choice.hidden += 1
                    }
                }
            }
        }
        return choice
    }

    /// Changes only the roots actually in the filtered result. An already partially
    /// checked folder stays partial; a bulk action must not reinstate unchecked children.
    func setShown(_ shown: Set<String>, in rule: JSON, on: Bool) {
        guard phase == .review, let id = rule.id.string, rule.status.string == "ready" else { return }
        let all = Set(items(rule).map(\.path))
        guard rule.items.double == Double(all.count) else { return }
        let scope = shown.intersection(all)
        guard !scope.isEmpty else { return }
        let old = selected.contains(id) ? all.subtracting(excluded) : []
        let new = on ? old.union(scope) : old.subtracting(scope)
        guard new != old else { return }
        if !parts.ticked.isEmpty {
            for path in old.symmetricDifference(new) { parts.whole(path) }
        }
        excluded.subtract(all)
        if new.isEmpty {
            selected.remove(id)
        } else {
            selected.insert(id)
            excluded.formUnion(all.subtracting(new))
        }
    }

    func setShown(_ choice: JunkChoices, on: Bool) {
        guard choice.plan == plan.plan.double, choice.query == filter.query, choice.group == onlyGroup else { return }
        for group in groups where onlyGroup == nil || group.id.string == onlyGroup {
            for rule in group.rules.array where rule.status.string == "ready" {
                setShown(Set(matchingItems(rule).map(\.path)), in: rule, on: on)
            }
        }
    }

    func deselectHidden() {
        for group in groups where onlyGroup == nil || group.id.string == onlyGroup {
            for rule in group.rules.array where rule.status.string == "ready" && selected.contains(rule.id.string ?? "") {
                let hidden = Set(items(rule).map(\.path)).subtracting(matchingItems(rule).map(\.path))
                setShown(hidden, in: rule, on: false)
            }
        }
    }

    func showSelected() {
        // onlyGroup is a scope, not a text filter: never bring other groups into Clean.
        filter.query = ""
        expanded.formUnion(activeSelection)
        let partialFolders = parts.children.keys.filter(parts.isPartial)
        parts.open.formUnion(partialFolders)
    }

    func approval() -> JunkApproval? {
        guard phase == .review, !plan.cached.bool, !plan.cancelled.bool, let plan = plan.plan.double.flatMap(Int.init(exactly:)), plan > 0 else { return nil }
        let choice = choices()
        guard choice.hidden == 0, choice.checked > 0 else { return nil }
        let active = activeSelection
        var ids: [String] = [], skip: [String] = [], roots: [String] = []
        for rule in rules {
            guard let id = rule.id.string, active.contains(id) else { continue }
            let all = items(rule).map(\.path)
            // The engine accepts a whole rule minus skips. A missing/incomplete listing
            // is not proof of which files it contains: never submit that rule.
            guard rule.status.string == "ready", !all.isEmpty, rule.items.double == Double(all.count),
                  Set(all).count == all.count else { return nil }
            let chosen = all.filter { !excluded.contains($0) }
            guard !chosen.isEmpty else { continue }
            ids.append(id)
            roots.append(contentsOf: chosen)
            skip.append(contentsOf: all.filter(excluded.contains))
        }
        guard roots.count == choice.checked else { return nil }
        let subtrees = parts.request(roots)
        guard !subtrees.values.contains(where: \.isEmpty) else { return nil }
        let targets = roots.flatMap { subtrees[$0] ?? [$0] }.sorted()
        return JunkApproval(plan: plan, rules: ids.sorted(), skip: skip.sorted(),
                            parts: subtrees, targets: targets, bytes: choice.bytes)
    }
}

extension PicksModel {
    var shown: [(name: String, indexes: [Int])] {
        groups.filter { only == nil || $0.name == only }.compactMap { group in
            let rows = filter.sorted(
                group.indexes.filter { filter.matches(items[$0].name.string ?? "", items[$0].path.string ?? "") },
                name: { self.items[$0].name.string ?? "" }, size: { self.items[$0].bytes.double ?? 0 })
            return rows.isEmpty ? nil : (group.name, rows)
        }
    }

    var hiddenCount: Int {
        selected.lazy.filter { index in
            guard self.items.indices.contains(index) else { return true }
            let item = self.items[index]
            return (self.only != nil && self.only != (item.group.string ?? "")) ||
                !self.filter.matches(item.name.string ?? "", item.path.string ?? "")
        }.count
    }

    func showSelected() {
        filter.query = ""
        only = nil
        let partialFolders = parts.children.keys.filter(parts.isPartial)
        parts.open.formUnion(partialFolders)
    }

    func deselectHidden() {
        let hidden = selected.subtracting(shown.flatMap(\.indexes))
        for i in hidden where !parts.ticked.isEmpty { parts.whole(path(i)) }
        selected.subtract(hidden)
    }

    func setShown(_ rows: [Int], on: Bool, forPlan plan: Double?) {
        let valid = Set(rows)
        guard phase == .review, plan != nil, plan == list.plan.double, valid == Set(shown.flatMap(\.indexes)) else { return }
        if on {
            selected.formUnion(valid) // preserve partial children on already selected rows
        } else {
            for i in selected.intersection(valid) where !parts.ticked.isEmpty { parts.whole(path(i)) }
            selected.subtract(valid)
        }
    }

    func approval() -> PicksApproval? {
        guard phase == .review, let plan = list.plan.double.flatMap(Int.init(exactly:)), plan > 0,
              !selected.isEmpty, hiddenCount == 0 else { return nil }
        let indexes = selected.sorted()
        var subtrees: [String: [String]] = [:]
        for i in indexes {
            let root = path(i)
            guard !root.isEmpty else { return nil }
            if parts.isPartial(root) { subtrees[String(i)] = parts.leaves(root) }
        }
        guard !subtrees.values.contains(where: \.isEmpty) else { return nil }
        let targets = indexes.flatMap { subtrees[String($0)] ?? [path($0)] }
        return .init(plan: plan, indexes: indexes, targets: targets, parts: subtrees, bytes: selectedBytes,
                     allCopies: groups.filter { $0.indexes.allSatisfy(selected.contains) }.count)
    }
}

struct HiddenSelectionNotice: View {
    let selected: Int
    let hidden: Int
    let deselectHidden: () -> Void

    var body: some View {
        if hidden > 0 {
            HStack {
                Label("Selected: \(selected). Hidden by this filter: \(hidden).", systemImage: "line.3.horizontal.decrease.circle")
                    .font(.app(13, weight: .medium)).foregroundStyle(Color.warn)
                Spacer()
                Button(String(localized: "Deselect hidden"), action: deselectHidden).controlSize(.small)
            }
        }
    }
}

/// A bounded, keyboard-cancelable confirmation. A short system alert cannot display
/// thousands of paths. Here even collapsed folders expose every actual partial target
/// (and a wholly selected folder appears as that folder, not a guessed descendant list).
struct RemovalReviewSheet: View {
    let title: String
    var detail: String?
    let targets: [String]
    let actionTitle: String
    let current: Bool
    let cancel: () -> Void
    let confirm: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(verbatim: title).font(.title3.bold()).accessibilityAddTraits(.isHeader)
            if let detail { Text(verbatim: detail).font(.callout) }
            Text("Paths to review: \(targets.count)").font(.headline).accessibilityAddTraits(.isHeader)
            Divider()
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 8) {
                    ForEach(targets.indices, id: \.self) { i in
                        Text(verbatim: targets[i]).font(.callout).textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            if !current { Text("The scan or selection changed. Close this review and check again.").foregroundStyle(.secondary) }
            Divider()
            HStack {
                Button(String(localized: "Cancel"), action: cancel).keyboardShortcut(.cancelAction)
                Spacer()
                Button(actionTitle, role: .destructive, action: confirm).disabled(!current || targets.isEmpty)
            }
        }
        .padding(20).frame(minWidth: 430, idealWidth: 540, minHeight: 300, idealHeight: 420)
    }
}
