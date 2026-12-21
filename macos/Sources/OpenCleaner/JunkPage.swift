import SwiftUI

/// System Junk on the Rust engine: scan (nothing removed) → review by rule → clean.
/// Lives as long as the window, like Space Lens, so a scan survives switching pages.
@MainActor @Observable
final class JunkModel {
    enum Phase { case idle, scanning, review, cleaning, done }

    private(set) var phase = Phase.idle
    /// The latest plan summary from the engine (partial while scanning, at most ~10 a second).
    private(set) var plan = JSON(nil) { didSet { itemsMemo = [:] } }
    var selected: Set<String> = []
    /// items unticked inside a selected rule (paths)
    var excluded: Set<String> = []
    var expanded: Set<String> = []
    /// a group the review is limited to (Developer Tools opens it on "developer"); nil: all
    var onlyGroup: String?
    var filter = ListFilter()
    /// a group whose ready rules are ticked when the review opens, because the user asked
    /// for exactly that ("Empty the Trash"); Clean still asks before anything goes
    var tickGroup: String?

    /// Ticks the ready rules of `tickGroup`, once.
    func applyTickGroup() {
        guard let g = tickGroup else { return }
        tickGroup = nil
        let ids = groups.filter { $0.id.string == g }.flatMap(\.rules.array)
            .filter { $0.status.string == "ready" }.compactMap(\.id.string)
        selected.formUnion(ids)
    }
    /// items opened in turn, with some of their children ticked
    var parts = Parts()
    private(set) var outcome = JSON(nil)
    private(set) var cleanProgress = JSON(nil)
    private(set) var error: String?
    @ObservationIgnored private var job: Task<Void, Never>?

    /// Progress events can come hundreds of times a second; the page needs ~10.
    static let progressInterval: TimeInterval = 0.1

    var groups: [JSON] { plan.groups.array }
    var rules: [JSON] { groups.flatMap(\.rules.array) }
    /// The ticked rules that Clean acts on: with the review limited to one group, only
    /// that group's (ticks in hidden groups never go unseen).
    var activeSelection: Set<String> {
        guard let only = onlyGroup else { return selected }
        let shown = Set(groups.filter { $0.id.string == only }.flatMap(\.rules.array).compactMap(\.id.string))
        return selected.intersection(shown)
    }
    var selectedBytes: Double {
        let active = activeSelection
        return rules.filter { active.contains($0.id.string ?? "") && $0.status.string == "ready" }
            .map(selectedBytes(of:)).reduce(0, +)
    }

    /// What goes of a ticked rule: all of it, less the items unticked inside it.
    func selectedBytes(of rule: JSON) -> Double {
        let items = self.items(rule)
        guard !items.isEmpty else { return rule.bytes.double ?? 0 }
        return items.filter { !excluded.contains($0.path) }
            .map { parts.bytes($0.path, whole: $0.bytes) }.reduce(0, +)
    }

    /// The items a rule found, biggest first (as the engine lists them).
    /// Parsed once per plan: the review reads a rule's items many times per redraw (sizes,
    /// sorting, ticks), and each read re-wrapped every [path, bytes] pair.
    func items(_ rule: JSON) -> [(path: String, bytes: Double)] {
        guard let id = rule.id.string else { return [] }
        if let hit = itemsMemo[id] { return hit }
        return phase == .scanning ? Self.parse(rule.paths.array) : []
    }

    @ObservationIgnored private var itemsMemo: [String: [(path: String, bytes: Double)]] = [:]

    /// Only the current immutable engine plan populates this index. SwiftUI may call
    /// a row from the old tree after a rescan; that row must not repopulate the cache.
    private func installReviewedPlan(_ final: JSON) {
        plan = final
        for rule in rules {
            if let id = rule.id.string { itemsMemo[id] = Self.parse(rule.paths.array) }
        }
    }

    private static func parse(_ raw: [JSON]) -> [(path: String, bytes: Double)] {
        raw.compactMap { pair in
            let p = pair.array
            guard p.count == 2, let path = p[0].string else { return nil }
            return (path, p[1].double ?? 0)
        }
    }

    func isOn(_ path: String, in rule: JSON) -> Bool {
        selected.contains(rule.id.string ?? "") && !excluded.contains(path)
    }

    func toggleChild(_ child: String, of path: String, in rule: JSON) {
        if !isOn(path, in: rule) {
            toggleItem(path, in: rule)
            _ = parts.toggle(child, root: path, rootOn: false)
        } else if !parts.toggle(child, root: path, rootOn: true) {
            toggleItem(path, in: rule)
        }
    }

    func toggleOpen(_ path: String) {
        let generation = plan.plan.double
        parts.toggleOpen(path) { [weak self] kids in
            guard let self, self.phase == .review, self.plan.plan.double == generation else { return }
            self.parts.children[path] = kids
        }
    }

    func toggleItem(_ path: String, in rule: JSON) {
        guard let id = rule.id.string else { return }
        defer { parts.whole(path) }
        if !selected.contains(id) {
            // ticking one item of an unticked rule: that item only
            selected.insert(id)
            excluded.formUnion(self.items(rule).map(\.path).filter { $0 != path })
        } else if excluded.contains(path) {
            excluded.remove(path)
        } else {
            excluded.insert(path)
            if self.items(rule).allSatisfy({ excluded.contains($0.path) }) {
                selected.remove(id)
                excluded.subtract(self.items(rule).map(\.path))
            }
        }
    }

    /// Quitting is not approval to clean a newly discovered folder. Across a rescan
    /// retain only exact, whole roots; a partial subtree must be reviewed again.
    func quit(_ bundleID: String) {
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
        running.forEach { $0.terminate() }
        let originalPlan = plan.plan.double
        Task {
            for _ in 0..<40 where running.contains(where: { !$0.isTerminated }) {
                try? await Task.sleep(for: .milliseconds(250))
            }
            guard phase == .review, originalPlan == plan.plan.double else { return }
            let full = Set(rules.flatMap { row in
                items(row).filter { isOn($0.path, in: row) && !parts.isPartial($0.path) }.map(\.path)
            })
            scan(keepingOnly: full)
        }
    }

    func scan(keepingOnly: Set<String>? = nil) {
        job?.cancel()
        phase = .scanning
        plan = JSON(nil)
        selected = []
        error = nil
        excluded = []
        expanded = []
        parts = Parts()
        job = Task {
            var final = JSON(nil)
            var shown = Date.distantPast
            for await event in Engine.run(["op": "scan", "list": true], latestOnly: true) {
                switch event.event.string {
                case "progress" where Date().timeIntervalSince(shown) >= Self.progressInterval:
                    plan = event
                    shown = Date()
                case "plan": final = event
                case "error": error = event.error.string
                default: break
                }
            }
            // stopped, or replaced by a newer scan: that one owns the page now
            guard !Task.isCancelled else { return }
            guard final.raw != nil else {
                if error == nil { error = String(localized: "The scan did not finish.") }
                phase = .idle
                return
            }
            finishScan(final, keepingOnly: keepingOnly)
        }
    }

    func finishScan(_ final: JSON, keepingOnly: Set<String>? = nil) {
        installReviewedPlan(final)
        if let only = onlyGroup, !groups.contains(where: { $0.id.string == only }) { onlyGroup = nil }
        selected = []
        excluded = []
        phase = .review
        if let keepingOnly {
            for row in rules where row.status.string == "ready" {
                setShown(keepingOnly, in: row, on: true)
            }
        } else {
            selected = Set(rules.filter { $0.status.string == "ready" && $0.default.bool }.compactMap(\.id.string))
            applyTickGroup()
        }
    }

    /// This model belongs to a separate, scoped Dashboard sheet: no regular scan, inherited
    /// selection, rule defaults, or group tick runs as a consequence of opening it.
    func reviewStorageGoal(_ preview: StorageGoalPreview) {
        guard phase == .idle else { return }
        reset()
        tickGroup = nil
        installReviewedPlan(preview.plan)
        phase = .review
    }

    func beginReview() -> JunkApproval? {
        let review = approval()
        if review == nil { error = String(localized: "The selection could not be verified. Scan again before continuing.") }
        return review
    }

    @discardableResult
    func clean(_ approved: JunkApproval,
               using run: @escaping ([String: Any]) -> AsyncStream<JSON> = { Engine.run($0, latestOnly: true) })
        -> Task<Void, Never>? {
        guard approval() == approved else {
            if phase == .review { error = String(localized: "The selection changed. Review it again before continuing.") }
            return nil
        }
        job?.cancel()
        phase = .cleaning
        error = nil
        cleanProgress = JSON(nil)
        job = Task {
            var final = JSON(nil)
            var shown = Date.distantPast
            for await event in run(approved.request) {
                switch event.event.string {
                case "progress" where Date().timeIntervalSince(shown) >= Self.progressInterval:
                    cleanProgress = event
                    shown = Date()
                case "cleaned": final = event
                default: break
                }
            }
            guard !Task.isCancelled else { return }
            if let message = final.error.string { error = message }
            outcome = final
            phase = .done
        }
        return job
    }

    func stop() {
        job?.cancel()
        job = nil
        if phase == .scanning { phase = .idle }
    }

    func reset() {
        stop()
        phase = .idle
        onlyGroup = nil
        filter = ListFilter()
        plan = JSON(nil)
        outcome = JSON(nil)
        selected = []
        excluded = []
        expanded = []
        parts = Parts()
        error = nil
    }
}

struct JunkPage: View {
    let tool: Tool
    @Bindable var model: JunkModel
    var goalOnly = false
    @State private var pending: JunkApproval?

    var body: some View {
        let choice = model.choices()
        VStack(spacing: 0) {
            switch model.phase {
            case .idle:
                Intro(module: .tool(tool.id), subtitle: tool.subtitle, points: tool.points)
                if let error = model.error { ErrorBanner(message: error) { model.scan() } }
            case .scanning, .review:
                review(choice)
            case .cleaning, .done:
                result
            }
            bar(choice)
        }
        .padding(.horizontal, Layout.side)
        .sheet(item: $pending) { approved in
            RemovalReviewSheet(title: String(localized: "Permanently delete \(approved.targets.count) selected items? Estimated space freed: \(bytes(approved.bytes)). This cannot be undone."),
                               detail: String(localized: "Cleaned items skip the Trash."),
                               targets: approved.targets, actionTitle: String(localized: "Delete Permanently"),
                               current: model.approval() == approved, cancel: { pending = nil },
                               confirm: { pending = nil; model.clean(approved) })
        }
    }

    private var header: some View {
        PageHeader(art: model.phase == .done ? "done" : tool.id, symbol: model.phase == .done ? "checkmark.seal" : tool.icon,
                   title: tool.title, status: status)
    }

    private var status: String {
        switch model.phase {
        case .idle: return ""
        case .scanning:
            let found = model.plan.bytes.double ?? 0
            return found > 0 ? String(localized: "Scanning… \(bytes(found)) found so far") : String(localized: "Scanning…")
        case .review: return String(localized: "\(bytes(model.plan.bytes.double ?? 0)) found. Nothing has been removed yet.")
        case .cleaning:
            let p = model.cleanProgress
            return String(localized: "Cleaning… \(bytes(p.bytes.double ?? 0)) freed")
        case .done:
            if let error = model.error { return error }
            return String(localized: "Done: \(bytes(model.outcome.bytes.double ?? 0)) freed")
        }
    }

    private func review(_ choice: JunkChoices) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            header
            if model.phase == .review {
                if let error = model.error { ErrorBanner(message: error) }
                FilterBar(filter: $model.filter)
                HStack(spacing: 10) {
                    GroupFilter(options: model.groups.compactMap { g in
                        guard let id = g.id.string else { return nil }
                        let ready = g.rules.array.filter { $0.status.string == "ready" }
                        return GroupFilter.Option(id: id, title: tr(g.title.string ?? id), count: ready.count,
                                               bytes: ready.reduce(0) { $0 + ($1.bytes.double ?? 0) })
                    }, only: Binding(get: { model.onlyGroup }, set: { model.onlyGroup = $0 }))
                    Spacer(minLength: 0)
                    SelectAllButton(
                        allOn: choice.allOn, risky: choice.risky,
                        select: { model.setShown(choice, on: true) }, deselect: { model.setShown(choice, on: false) })
                        .disabled(choice.visible == 0)
                }
                HiddenSelectionNotice(selected: choice.checked, hidden: choice.hidden, deselectHidden: model.deselectHidden)
                if choice.outsideGroup > 0 {
                    Text("Selected outside this group (not included): \(choice.outsideGroup).")
                        .font(.app(12)).foregroundStyle(.dim)
                }
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    ForEach(model.groups.filter { model.onlyGroup == nil || $0.id.string == model.onlyGroup }, id: \.id.string) { group in
                        let rules = shownRules(group)
                        if !rules.isEmpty {
                            VStack(alignment: .leading, spacing: 4) {
                                HStack(spacing: 6) {
                                    if group.id.string == "privacy" {
                                        Art(id: "privacy", symbol: "hand.raised", size: 26).accessibilityHidden(true)
                                    }
                                    Text(tr(group.title.string ?? "")).font(.app(13, weight: .semibold)).foregroundStyle(.dim)
                                }
                                .padding(.leading, 12)
                                .accessibilityAddTraits(.isHeader)
                                ForEach(rules, id: \.id.string) { rule in ruleRow(rule) }
                                if group.id.string == "privacy" {
                                    Text("Safari is not listed: macOS protects its history and cookies.")
                                        .font(.app(12)).foregroundStyle(.dim).padding(.leading, 12)
                                }
                            }
                        }
                    }
                    if model.groups.isEmpty {
                        HStack(spacing: 10) {
                            ProgressView().controlSize(.small)
                            Text("Looking through caches, logs and app data…").foregroundStyle(.dim)
                        }
                        .padding(8)
                    } else if model.phase == .review, !model.filter.query.isEmpty, model.groups.filter({ model.onlyGroup == nil || $0.id.string == model.onlyGroup }).allSatisfy({ shownRules($0).isEmpty }) {
                        EmptyState(symbol: "magnifyingglass", title: String(localized: "No matches"),
                                   message: String(localized: "Nothing found matches “\(model.filter.query)”."))
                    }
                }
                // fill the panel even before the first rows arrive
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
            }
            .brightScroller()
            .glassPanel()
            .quickLookList()
        }
    }

    /// A rule stays when its title or one of its items matches the search.
    private func shownRules(_ group: JSON) -> [JSON] {
        model.filter.sorted(group.rules.array.filter { model.filter.matches(tr($0.title.string ?? "")) || !model.matchingItems($0).isEmpty },
                      name: { tr($0.title.string ?? "") }, size: { $0.bytes.double ?? 0 })
    }

    /// All of a rule's items when its title matches, else the items whose path does.
    private func shownItems(_ rule: JSON) -> [(path: String, bytes: Double)] {
        model.filter.sorted(model.matchingItems(rule), name: { URL(fileURLWithPath: $0.path).lastPathComponent }, size: \.bytes)
    }

    private func ruleRow(_ rule: JSON) -> some View {
        let id = rule.id.string ?? ""
        let all = model.items(rule)
        let ready = rule.status.string == "ready" && model.phase == .review && !all.isEmpty && rule.items.double == Double(all.count)
        let items = model.matchingItems(rule)
        let checked = model.selected.contains(id) ? items.filter { !model.excluded.contains($0.path) } : []
        let on = !checked.isEmpty
        let partial = on && (checked.count < items.count || checked.contains { model.parts.isPartial($0.path) })
        let pathMatch = ready && !model.filter.matches(tr(rule.title.string ?? ""))
        let open = pathMatch || model.expanded.contains(id)
        let total = pathMatch ? items.reduce(0) { $0 + $1.bytes } : rule.bytes.double ?? 0
        let picked = checked.reduce(0) { $0 + model.parts.bytes($1.path, whole: $1.bytes) }
        return VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: partial ? "minus.circle.fill" : on && ready ? "checkmark.circle.fill" : "circle")
                    .font(.app(17))
                    .opacity(ready ? 1 : 0.35)
                VStack(alignment: .leading, spacing: 2) {
                    Text(tr(rule.title.string ?? id)).font(.app(14, weight: .medium))
                    if let app = rule.in_use_by.string, rule.status.string == "in_use" {
                        HStack(spacing: 8) {
                            Text("Skipped while \(app) is open").font(.app(12)).foregroundStyle(Color.warn)
                            if let bundleID = rule.in_use_id.string, model.phase == .review {
                                Button(String(localized: "Quit \(app)")) { model.quit(bundleID) }
                                    .controlSize(.small)
                                    .help(String(localized: "Quit it, then scan again: this row can then be cleaned"))
                            }
                        }
                    } else if let note = rule.note.string, !note.isEmpty {
                        Text(tr(note)).font(.app(12)).foregroundStyle(.dim).fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer()
                if rule.status.string != "in_use" {
                    Text(verbatim: sizeText(total, selected: picked, partial: partial))
                        .font(.app(14)).monospacedDigit()
                } else if let held = rule.bytes.double, held > 0 {
                    // what quitting the app frees
                    Text(verbatim: shortBytes(held)).font(.app(14)).monospacedDigit().foregroundStyle(.dim)
                }
                if ready && !items.isEmpty && !pathMatch {
                    Button {
                        if open { model.expanded.remove(id) } else { model.expanded.insert(id) }
                    } label: {
                        Image(systemName: "chevron.right")
                            .rotationEffect(.degrees(open ? 90 : 0))
                            .frame(width: 22, height: 22)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(String(localized: "Show items"))
                    .accessibilityLabel(String(localized: "Show items"))
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 8)
            .checkRow(on && ready, partial: partial, enabled: ready) {
                guard ready else { return }
                model.setShown(Set(items.map(\.path)), in: rule, on: checked.count != items.count)
            }
            if open && ready {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(shownItems(rule), id: \.path) { item in itemRow(item, in: rule) }
                }
                .padding(.leading, 29).padding(.bottom, 6)
            }
        }
        .background(RoundedRectangle(cornerRadius: 12).fill(.white.opacity(on && ready ? 0.12 : 0)))
    }

    private func itemRow(_ item: (path: String, bytes: Double), in rule: JSON) -> some View {
        let on = model.isOn(item.path, in: rule)
        let partial = on && model.parts.isPartial(item.path)
        let open = model.parts.open.contains(item.path)
        let url = URL(fileURLWithPath: item.path)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: partial ? "minus.circle.fill" : on ? "checkmark.circle.fill" : "circle").font(.app(14))
                Text(verbatim: url.deletingLastPathComponent().lastPathComponent + "/" + url.lastPathComponent)
                    .font(.app(12)).lineLimit(1).truncationMode(.middle)
                    .help(item.path)
                Spacer()
                Text(verbatim: sizeText(item.bytes, selected: model.parts.bytes(item.path, whole: item.bytes), partial: partial))
                    .font(.app(12)).monospacedDigit().foregroundStyle(.dim)
                if Parts.canOpen(item.path) {
                    OpenButton(open: open) { model.toggleOpen(item.path) }
                } else {
                    Color.clear.frame(width: 22, height: 1)
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 4)
            .checkRow(on, partial: partial) { model.toggleItem(item.path, in: rule) }
            .peekable(item.path)
            .contextMenu { FileMenu(path: item.path) }
            if open {
                PartRows(parent: item.path, parts: model.parts, parentOn: on,
                         toggle: { model.toggleChild($0, of: item.path, in: rule) }, open: model.toggleOpen)
                    .padding(.leading, 24)
            }
        }
    }

    private var result: some View {
        VStack(alignment: .leading, spacing: 16) {
            header
            if model.phase == .done {
                let o = model.outcome
                VStack(alignment: .leading, spacing: 6) {
                    Text("\(Int(o.removed.double ?? 0)) items removed, \(bytes(o.bytes.double ?? 0)) freed")
                    if (o.skipped.double ?? 0) > 0 {
                        Text("\(Int(o.skipped.double ?? 0)) items left alone: in use or changed since the scan").foregroundStyle(.dim)
                    }
                    if (o.failed.double ?? 0) > 0 {
                        Text("\(Int(o.failed.double ?? 0)) items could not be removed").foregroundStyle(Color.warn)
                        if let first = o.first_failure.string {
                            Text(verbatim: first)
                                .foregroundStyle(Color.warn)
                                .font(.app(12))
                                .textSelection(.enabled)
                        }
                        if let area = MacPermissionArea(o.first_failure_permission) {
                            MacPermissionButton(area: area)
                        }
                    }
                }
                .font(.app(15, weight: .medium))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(18)
                .glassPanel()
            } else {
                RemovalProgress(progress: model.cleanProgress)
            }
            Spacer()
        }
    }

    private func bar(_ choice: JunkChoices) -> some View {
        ActionBar {
            if !goalOnly && (model.phase == .review || model.phase == .done) {
                Button(String(localized: "Start Over")) { model.reset() }.buttonStyle(.pill)
            }
        } center: {
            switch model.phase {
            case .idle: BigButton(title: String(localized: "Scan"), returnKey: true) { model.scan() }
            case .scanning, .cleaning: BigButton(title: "", busy: true) {}
            case .review:
                if choice.hidden > 0 {
                    BigButton(title: String(localized: "Show selected items")) { model.showSelected() }
                } else {
                    BigButton(title: String(localized: "Delete Permanently")) {
                        pending = model.beginReview()
                    }
                    .disabled(choice.checked == 0)
                }
            case .done:
                if !goalOnly { BigButton(title: String(localized: "Scan"), returnKey: true) { model.scan() } }
            }
        } trailing: {
            if model.phase == .scanning {
                Button(String(localized: "Stop")) { model.stop() }.buttonStyle(.pill).keyboardShortcut(.cancelAction)
            } else if model.phase == .review {
                Text(verbatim: bytes(choice.bytes)).font(.app(17, weight: .semibold)).monospacedDigit()
            }
        }
    }
}

/// How far a removal is: a bar over the items, the one being removed now, bytes freed.
struct RemovalProgress: View {
    let progress: JSON
    var retained = false

    var body: some View {
        let p = progress
        let done = ["removed", "skipped", "failed"].compactMap { p[$0].double }.reduce(0, +)
        let total = max(p.total.double ?? 1, 1)
        VStack(alignment: .leading, spacing: 8) {
            ProgressView(value: min(done, total), total: total).brightScroller()
            HStack {
                if let current = p.current.string {
                    Text("Removing \(URL(fileURLWithPath: current).lastPathComponent)")
                        .lineLimit(1).truncationMode(.middle).help(current)
                }
                Spacer()
                if retained {
                    Text("\(Int(done)) of \(Int(total))").monospacedDigit()
                } else {
                    Text("\(Int(done)) of \(Int(total)) · \(bytes(p.bytes.double ?? 0)) freed").monospacedDigit()
                }
            }
            .font(.app(12)).foregroundStyle(.dim)
        }
    }
}
