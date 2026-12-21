import SwiftUI

/// A pick list from the engine (installers, project build folders, an app and its
/// leftovers): find → pick → act. Nothing is touched until `act`, and the engine checks
/// every item again right before.
@MainActor @Observable
final class PicksModel {
    enum Phase { case idle, finding, review, acting, done }

    private(set) var phase = Phase.idle
    private(set) var list = JSON(nil) {
        // parsed once here, not on every read: rows, filters and sums index into them
        didSet {
            items = list.items.array
            groups = Self.grouped(items)
        }
    }
    private(set) var items: [JSON] = []
    /// Items in list order, grouped by what they belong to (an app, a project…).
    private(set) var groups: [(name: String, indexes: [Int])] = []
    var selected: Set<Int> = []
    var filter = ListFilter()
    var only: String?
    var parts = Parts()
    private(set) var outcome = JSON(nil)
    private(set) var progress = JSON(nil)
    private(set) var error: String?
    @ObservationIgnored private var job: Task<Void, Never>?

    var selectedBytes: Double {
        selected.filter(items.indices.contains).map { parts.bytes(path($0), whole: items[$0].bytes.double ?? 0) }
            .reduce(0, +)
    }

    func path(_ i: Int) -> String { items.indices.contains(i) ? items[i].path.string ?? "" : "" }

    func toggle(_ i: Int) {
        if selected.contains(i) { selected.remove(i) } else { selected.insert(i) }
        parts.whole(path(i))
    }

    /// Ticks or unticks something at any depth inside item `i`.
    func toggle(child: String, of i: Int) {
        if parts.toggle(child, root: path(i), rootOn: selected.contains(i)) {
            selected.insert(i)
        } else {
            selected.remove(i)
        }
    }

    func toggleOpen(_ p: String) {
        let generation = list.plan.double
        parts.toggleOpen(p) { [weak self] kids in
            guard let self, self.phase == .review, self.list.plan.double == generation else { return }
            self.parts.children[p] = kids
        }
    }

    static func grouped(_ items: [JSON]) -> [(name: String, indexes: [Int])] {
        var order: [String] = []
        var byGroup: [String: [Int]] = [:]
        for (i, item) in items.enumerated() {
            let g = item.group.string ?? ""
            if byGroup[g] == nil { order.append(g) }
            byGroup[g, default: []].append(i)
        }
        return order.map { ($0, byGroup[$0] ?? []) }
    }

    func find(_ request: [String: Any]) {
        job?.cancel()
        phase = .finding
        only = nil
        filter = ListFilter()
        selected = []
        list = JSON(nil)
        parts = Parts()
        error = nil
        job = Task {
            var found = JSON(nil)
            for await event in Engine.run(request, latestOnly: true) {
                switch event.event.string {
                case "picks": found = event
                case "error": error = event.error.string
                default: break
                }
            }
            // stopped, or replaced by a newer search
            guard !Task.isCancelled else { return }
            guard found.raw != nil else {
                if error == nil { error = String(localized: "The search did not finish.") }
                phase = .idle
                return
            }
            finishFind(found)
        }
    }

    func finishFind(_ found: JSON) {
        list = found
        selected = Set(items.indices.filter { items[$0].preselect.bool })
        phase = .review
    }

    func beginReview() -> PicksApproval? {
        let review = approval()
        if review == nil { error = String(localized: "The selection could not be verified. Scan again before continuing.") }
        return review
    }

    @discardableResult
    func act(_ approved: PicksApproval,
             using run: @escaping ([String: Any]) -> AsyncStream<JSON> = { Engine.run($0, latestOnly: true) })
        -> Task<Void, Never>? {
        guard approval() == approved else {
            if phase == .review { error = String(localized: "The selection changed. Review it again before continuing.") }
            return nil
        }
        job?.cancel()
        phase = .acting
        error = nil
        progress = JSON(nil)
        job = Task {
            var final = JSON(nil)
            var shown = Date.distantPast
            for await event in run(approved.request) {
                switch event.event.string {
                case "progress" where Date().timeIntervalSince(shown) >= JunkModel.progressInterval:
                    progress = event
                    shown = Date()
                case "removed": final = event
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
        if phase == .finding { phase = .idle }
    }

    func reset() {
        stop()
        phase = .idle
        only = nil
        filter = ListFilter()
        list = JSON(nil)
        outcome = JSON(nil)
        selected = []
        parts = Parts()
        error = nil
    }
}

/// What a pick is, in the user's language. The engine sends the parts (`kind`, `age_days`,
/// `idle_days`, `place`, `flags`); `detail` is its English sentence, used when there are none.
enum PickText {
    static func detail(_ item: JSON) -> String {
        let flags = Set(item.flags.strings)
        if flags.contains("dot") { return hidden(item, flags) }
        if let days = item.idle_days.double {
            return String(localized: "Not opened for \(Int(days)) days")
        }
        if let days = item.age_days.double, let kind = item.kind.string {
            if Int(days) == 0 {
                return kind == "screenshot" ? String(localized: "Screenshot · today") : String(localized: "\(kind) · today")
            }
            return kind == "screenshot"
                ? String(localized: "Screenshot · \(Int(days)) days old")
                : String(localized: "\(kind) · \(Int(days)) days old")
        }
        if let place = item.place.string {
            if flags.contains("kept") { return String(localized: "\(place) · oldest, kept") }
            // an APFS clone: its blocks are shared, so the Trash gets nothing back
            return item.bytes.double == 0
                ? place + " · " + String(localized: "shares its data with the other copy: removing it frees no space")
                : place
        }
        if let kind = item.kind.string {
            var text = tr(kind)
            if flags.contains("git_unknown") { text += " · " + String(localized: "git status unknown") }
            if flags.contains("active") { text += " · " + String(localized: "active this week") }
            return text
        }
        let text = tr(item.detail.string ?? "")
        return flags.contains("shared") ? text + " · " + String(localized: "also used by the other copy of this app") : text
    }

    /// A hidden home item: what it holds, whether its app is still there, when anything in
    /// it last changed.
    private static func hidden(_ item: JSON, _ flags: Set<String>) -> String {
        let owner = item.kind.string ?? ""
        var parts: [String] = []
        if flags.contains("inner") {
            parts.append(owner)
            parts.append(String(localized: "\(item.place.string ?? "") is newer"))
        }
        if flags.contains("backup") { parts.append(String(localized: "Backup of \(owner)")) }
        if flags.contains("rebuilt") { parts.append(String(localized: "zsh rebuilds it when needed")) }
        if flags.contains("cache") { parts.append(String(localized: "\(owner) cache, downloaded again when needed")) }
        if flags.contains("tool") { parts.append(String(localized: "\(owner) installation")) }
        if flags.contains("data") { parts.append(String(localized: "\(owner) settings and data")) }
        if flags.contains("missing") { parts.append(String(localized: "\(owner) is not installed")) }
        let days = Int(item.changed_days.double ?? 0)
        if flags.contains("inner") {
            parts.append(days == 0 ? String(localized: "installed today") : String(localized: "installed \(days) days ago"))
        } else {
        parts.append(days == 0 ? String(localized: "last used today")
                     : days == 1 ? String(localized: "last used yesterday")
                     : String(localized: "last used \(days) days ago"))
        }
        if flags.contains("newest") { parts.append(String(localized: "newest, not ticked")) }
        return parts.joined(separator: " · ")
    }

    /// A group's header: a duplicate set ("a.zip · 2 copies" from the engine) says how many copies it has.
    static func group(_ name: String, first: JSON?) -> String {
        if let first, first.flags.strings.contains("inner") {
            return String(localized: "Old versions: \(first.kind.string ?? "")")
        }
        if first?.flags.strings.contains("dot") == true { return tr(name) }
        guard let copies = first?.copies.double, let cut = name.range(of: " · ", options: .backwards) else { return name }
        return String(localized: "\(String(name[..<cut.lowerBound])) · \(Int(copies)) copies")
    }
}

/// The checkbox list of a pick list, grouped.
struct PicksList: View {
    @Bindable var model: PicksModel

    var body: some View {
        VStack(spacing: 10) {
            if model.phase == .review {
                if let error = model.error { ErrorBanner(message: error) }
                if !model.items.isEmpty {
                    FilterBar(filter: $model.filter)
                    HStack(alignment: .center, spacing: 10) {
                        GroupFilter(options: groupOptions, only: $model.only)
                        Spacer(minLength: 0)
                        let rows = model.shown.flatMap(\.indexes)
                        let plan = model.list.plan.double
                        SelectAllButton(
                            allOn: !rows.isEmpty && rows.allSatisfy(model.selected.contains),
                            risky: rows.filter { !model.selected.contains($0) && model.items[$0].preselect.bool != true }.count,
                            select: { model.setShown(rows, on: true, forPlan: plan) },
                            deselect: { model.setShown(rows, on: false, forPlan: plan) })
                            .disabled(rows.isEmpty)
                    }
                    HiddenSelectionNotice(selected: model.selected.count, hidden: model.hiddenCount, deselectHidden: model.deselectHidden)
                }
            }
            list
        }
    }

    private var groupOptions: [GroupFilter.Option] {
        model.groups.filter { !$0.name.isEmpty }.map { g in
            GroupFilter.Option(id: g.name, title: PickText.group(g.name, first: g.indexes.first.map { model.items[$0] }),
                            count: g.indexes.count, bytes: g.indexes.reduce(0) { $0 + (model.items[$1].bytes.double ?? 0) })
        }
    }

    private var list: some View {
        let shown = model.shown
        return ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                ForEach(shown, id: \.name) { group in
                    // rows are keyed by the item's path, and indexes are checked against the
                    // current list: a new list (rescan, Start Over, after removing) can arrive
                    // while SwiftUI still holds rows built from the old one
                    let rows = group.indexes.filter(model.items.indices.contains)
                        .map { (index: $0, key: model.items[$0].path.string ?? "\($0)") }
                    LazyVStack(alignment: .leading, spacing: 2) {
                        if !group.name.isEmpty {
                            Text(verbatim: PickText.group(group.name, first: rows.first.map { model.items[$0.index] }))
                                .font(.app(13, weight: .semibold)).foregroundStyle(.dim)
                                .lineLimit(1).truncationMode(.head).padding(.leading, 12)
                                .accessibilityAddTraits(.isHeader)
                        }
                        // the key is computed here, with the list it came from: the row body may
                        // run again after the list changed, and only reads through the guarded row()
                        ForEach(rows, id: \.key) { r in row(r.index) }
                    }
                }
                if shown.isEmpty {
                    if model.filter.query.isEmpty {
                        EmptyState(symbol: "checkmark.circle", title: String(localized: "Nothing found."),
                                   message: String(localized: "There is nothing here to remove."))
                    } else {
                        EmptyState(symbol: "magnifyingglass", title: String(localized: "No matches"),
                                   message: String(localized: "Nothing found matches “\(model.filter.query)”."))
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(12)
        }
        .brightScroller()
        .glassPanel()
        .quickLookList()
    }

    /// A row re-renders on its own when the list changes, possibly before its parent drops
    /// it: an index past the new list draws nothing instead of crashing.
    @ViewBuilder private func row(_ i: Int) -> some View {
        if model.items.indices.contains(i) { rowBody(i) }
    }

    private func rowBody(_ i: Int) -> some View {
        let item = model.items[i]
        let path = item.path.string ?? ""
        let on = model.selected.contains(i)
        let partial = on && model.parts.isPartial(path)
        let open = model.parts.open.contains(path)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: partial ? "minus.circle.fill" : on ? "checkmark.circle.fill" : "circle").font(.app(17))
                Image(nsImage: fileIcon(path)).resizable().frame(width: 28, height: 28)
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: item.name.string ?? "?").font(.app(14, weight: .medium)).lineLimit(1)
                    Text(verbatim: PickText.detail(item)).font(.app(12)).foregroundStyle(.dim).lineLimit(1)
                }
                Spacer()
                Text(verbatim: sizeText(item.bytes.double ?? 0, selected: model.parts.bytes(path, whole: item.bytes.double ?? 0), partial: partial))
                    .font(.app(14)).monospacedDigit()
                if model.phase == .review && Parts.canOpen(path) {
                    OpenButton(open: open) { model.toggleOpen(path) }
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 6)
            .checkRow(on, partial: partial, enabled: model.phase == .review) { if model.phase == .review { model.toggle(i) } }
            .peekable(path)
            .contextMenu { FileMenu(path: path) }
            if open && model.phase == .review {
                PartRows(parent: path, parts: model.parts, parentOn: on, toggle: { model.toggle(child: $0, of: i) }, open: model.toggleOpen)
                    .padding(.leading, 40).padding(.bottom, 6)
            }
        }
        .background(RoundedRectangle(cornerRadius: 12).fill(.white.opacity(on ? 0.12 : 0)))
    }
}

/// What happened after `act`.
struct PicksOutcome: View {
    let outcome: JSON
    let error: String?
    let kind: PicksKind

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let error { Text(verbatim: error).foregroundStyle(Color.warn) }
            let removed = Int(outcome.removed.double ?? 0)
            switch kind {
            case .trash: Text("\(removed) items moved to the Trash (\(bytes(outcome.trashed_bytes.double ?? 0))).")
            case .slim: Text("Intel code removed: \(bytes(outcome.slimmed_bytes.double ?? 0)). The originals were kept.")
            case .delete: Text("\(removed) items removed, \(bytes(outcome.bytes.double ?? 0)) freed")
            }
            if (outcome.skipped.double ?? 0) > 0 {
                Text("\(Int(outcome.skipped.double ?? 0)) items left alone: in use or changed since the scan").foregroundStyle(.dim)
            }
            if (outcome.failed.double ?? 0) > 0 {
                Text("\(Int(outcome.failed.double ?? 0)) items could not be removed").foregroundStyle(Color.warn)
                if let first = outcome.first_failure.string {
                    Text(verbatim: first).font(.app(12)).foregroundStyle(.dim).textSelection(.enabled)
                }
                if let area = MacPermissionArea(outcome.first_failure_permission) {
                    MacPermissionButton(area: area)
                }
            }
            if kind != .delete && removed > 0 {
                if kind == .trash {
                    Text("Moving to Trash does not free space until it is emptied.")
                        .font(.app(13)).foregroundStyle(.dim)
                }
                let receipts = TrashReceipt.parse(outcome.undo)
                TrashUndo(receipts)
                    .id(receipts)
                    .padding(.top, 6)
            }
        }
        .font(.app(15, weight: .medium))
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(18)
        .glassPanel()
    }
}

/// What a pick list does to the picked items.
enum PicksKind {
    /// to the Trash (installers)
    case trash
    /// deleted (rebuildable build folders)
    case delete
    /// Intel code removed (the original app goes to the Trash)
    case slim
}

/// Installers, Project Junk and Slim Apps: one engine request finds the items.
struct PicksPage: View {
    let tool: Tool
    let request: [String: Any]
    let kind: PicksKind
    let model: PicksModel
    @State private var pending: PicksApproval?

    var body: some View {
        VStack(spacing: 0) {
            if model.phase == .idle {
                Intro(module: .tool(tool.id), subtitle: tool.subtitle, points: tool.points)
                if let error = model.error { ErrorBanner(message: error) { model.find(request) } }
            } else {
                VStack(alignment: .leading, spacing: 14) {
                    PageHeader(art: model.phase == .done ? "done" : tool.id, symbol: model.phase == .done ? "checkmark.seal" : tool.icon,
                               title: tool.title, status: status)
                    switch model.phase {
                    case .finding: LoadingState(text: String(localized: "Looking…"))
                    case .done: PicksOutcome(outcome: model.outcome, error: model.error, kind: kind); Spacer()
                    case .acting: RemovalProgress(progress: model.progress, retained: kind != .delete); PicksList(model: model)
                    default: PicksList(model: model)
                    }
                }
            }
            bar
        }
        .padding(.horizontal, Layout.side)
        .sheet(item: $pending) { approved in
            RemovalReviewSheet(title: confirmText(approved), detail: detail(approved), targets: approved.targets,
                               actionTitle: actionTitle, current: model.approval() == approved,
                               cancel: { pending = nil }, confirm: { pending = nil; model.act(approved) })
        }
    }

    private func detail(_ approved: PicksApproval) -> String? {
        if tool.id == "duplicates", approved.allCopies > 0 {
            return String(localized: "Groups with all copies selected: \(approved.allCopies). These groups are skipped to keep at least one copy.")
        }
        if kind == .delete { return String(localized: "Deleted items skip the Trash. This cannot be undone.") }
        return nil
    }

    private var actionTitle: String {
        switch kind {
        case .trash: String(localized: "Move to Trash")
        case .delete: String(localized: "Delete Permanently")
        case .slim: String(localized: "Slim")
        }
    }

    private func confirmText(_ approved: PicksApproval) -> String {
        let count = approved.targets.count
        let size = bytes(approved.bytes)
        if kind == .delete && !approved.parts.isEmpty {
            return String(localized: "Permanently delete \(count) selected files or folders? Estimated space freed: \(size).")
        }
        return switch kind {
        case .trash: String(localized: "Move \(count) items (\(size)) to the Trash? This does not free space yet.")
        case .delete: String(localized: "Permanently delete \(count) build folders? Estimated space freed: \(size). They are rebuilt the next time you build.")
        case .slim: String(localized: "Remove the Intel code from \(count) apps (\(size))? Each app is checked first; the originals go to the Trash.")
        }
    }

    private var status: String {
        switch model.phase {
        case .idle: ""
        case .finding: String(localized: "Looking…")
        case .review: model.items.isEmpty ? String(localized: "Nothing found.")
            : String(localized: "\(model.items.count) found, \(bytes(model.list.bytes.double ?? 0)). Nothing has been removed yet.")
        case .acting: String(localized: "Working…")
        case .done: switch kind {
            case .trash: String(localized: "\(Int(model.outcome.removed.double ?? 0)) items moved to the Trash.")
            case .slim: String(localized: "Slim Apps completed.")
            case .delete: String(localized: "Done: \(bytes(model.outcome.bytes.double ?? 0)) freed")
            }
        }
    }

    private var bar: some View {
        ActionBar {
            if model.phase == .review || model.phase == .done {
                Button(String(localized: "Start Over")) { model.reset() }.buttonStyle(.pill)
            }
        } center: {
            switch model.phase {
            case .idle, .done: BigButton(title: String(localized: "Scan"), returnKey: true) { model.find(request) }
            case .finding, .acting: BigButton(title: "", busy: true) {}
            case .review:
                if model.hiddenCount > 0 {
                    BigButton(title: String(localized: "Show selected items")) { model.showSelected() }
                } else {
                    BigButton(title: actionTitle) {
                        pending = model.beginReview()
                    }.disabled(model.selected.isEmpty)
                }
            }
        } trailing: {
            if model.phase == .finding {
                Button(String(localized: "Stop")) { model.stop() }.buttonStyle(.pill).keyboardShortcut(.cancelAction)
            } else if model.phase == .review {
                Text(verbatim: bytes(model.selectedBytes)).font(.app(17, weight: .semibold)).monospacedDigit()
            }
        }
    }
}

/// Uninstaller on the engine: the app list at once (sizes fill in), pick apps, review
/// each app's leftovers, move them to the Trash.
@MainActor @Observable
final class AppsModel {
    private(set) var apps: [JSON]?
    private(set) var sizes: [Double] = []
    /// App indexes stay fixed while size updates arrive.
    private var indexByPath: [String: Int] = [:]
    private(set) var shown: [JSON] = []
    var chosen: Set<String> = []
    var hiddenChosen: Int {
        guard !chosen.isEmpty, !query.isEmpty else { return 0 }
        return chosen.subtracting(shown.compactMap(\.path.string)).count
    }
    var query = "" { didSet { if query != oldValue { updateShown() } } }
    let picks = PicksModel()
    @ObservationIgnored private var job: Task<Void, Never>?

    /// Asks the app to quit (it may still ask to save), then lists the apps again once it
    /// has gone, or after 10 seconds.
    func quit(_ bundleID: String) {
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
        running.forEach { $0.terminate() }
        Task {
            for _ in 0..<40 where running.contains(where: { !$0.isTerminated }) {
                try? await Task.sleep(for: .milliseconds(250))
            }
            load()
        }
    }

    func load() {
        job?.cancel()
        job = Task {
            for await event in Engine.run(["op": "apps"]) {
                receive(event)
            }
        }
    }

    func receive(_ event: JSON) {
        switch event.event.string {
        case "apps":
            apps = event.apps.array
            if picks.phase == .idle { chosen.formIntersection((apps ?? []).compactMap(\.path.string)) }
            sizes = Array(repeating: 0, count: apps?.count ?? 0)
            indexByPath = Dictionary((apps ?? []).enumerated().map { ($0.element.path.string ?? "", $0.offset) }, uniquingKeysWith: { a, _ in a })
        case "sizes":
            let fresh = event.sizes.array.compactMap(\.double)
            guard fresh != sizes else { return }
            sizes = fresh
        default: return
        }
        updateShown()
    }

    func size(at path: String) -> Double? {
        guard let index = indexByPath[path], sizes.indices.contains(index), sizes[index] > 0 else { return nil }
        return sizes[index]
    }

    func size(of app: JSON) -> Double? { size(at: app.path.string ?? "") }

    private func updateShown() {
        let all = apps ?? []
        let q = query.trimmingCharacters(in: .whitespaces)
        let list = q.isEmpty ? all : all.filter { ($0.name.string ?? "").localizedCaseInsensitiveContains(q) }
        shown = list.sorted { (size(of: $0) ?? 0) > (size(of: $1) ?? 0) }
    }

    func review() {
        guard hiddenChosen == 0 else { return }
        picks.find(["op": "uninstall_plan", "paths": Array(chosen)])
    }

    /// Apps dropped on the page: the engine refuses any it does not list as installed.
    func uninstall(_ paths: [String]) {
        picks.reset()
        query = ""
        chosen = Set(paths)
        review()
    }

    func startOver() {
        picks.reset()
        chosen = []
        load()
    }
}

struct UninstallerPage: View {
    @Bindable var model: AppsModel
    @State private var pending: PicksApproval?

    private var picks: PicksModel { model.picks }

    var body: some View {
        VStack(spacing: 14) {
            PageHeader(art: picks.phase == .done ? "done" : "uninstaller", symbol: picks.phase == .done ? "checkmark.seal" : Module.uninstaller.icon,
                       title: String(localized: "Uninstaller"), status: subtitle) {
                if picks.phase == .idle { search }
            }

            switch picks.phase {
            case .idle:
                HiddenSelectionNotice(selected: model.chosen.count, hidden: model.hiddenChosen) {
                    model.chosen.formIntersection(model.shown.compactMap(\.path.string))
                }
                appList
            case .finding: LoadingState(text: String(localized: "Looking for what these apps left behind…"))
            case .acting: RemovalProgress(progress: picks.progress, retained: true); Spacer()
            case .review: PicksList(model: picks)
            case .done: PicksOutcome(outcome: picks.outcome, error: picks.error, kind: .trash); Spacer()
            }
            bar
        }
        .padding(.horizontal, Layout.side)
        .task { if model.apps == nil { model.load() } }
        // an app dragged in from Finder goes straight to the review of what it leaves behind
        .contentShape(Rectangle())
        .dropDestination(for: URL.self) { urls, _ in
            let apps = urls.filter { $0.pathExtension == "app" }.map(\.path)
            guard !apps.isEmpty, picks.phase != .acting else { return false }
            model.uninstall(apps)
            return true
        }
        .sheet(item: $pending) { approved in
            RemovalReviewSheet(title: String(localized: "Move \(approved.targets.count) items (\(bytes(approved.bytes))) to the Trash? This does not free space yet."),
                               targets: approved.targets, actionTitle: String(localized: "Move to Trash"),
                               current: picks.approval() == approved, cancel: { pending = nil },
                               confirm: { pending = nil; picks.act(approved) })
        }
    }

    private var subtitle: String {
        switch picks.phase {
        case .idle: String(localized: "Remove apps together with their caches, preferences and support files.")
        case .finding: String(localized: "Looking for what these apps left behind…")
        case .review: String(localized: "Review what goes to the Trash. Nothing has been removed yet.")
        case .acting: String(localized: "Working…")
        case .done: String(localized: "\(Int(picks.outcome.removed.double ?? 0)) items moved to the Trash.")
        }
    }

    private var search: some View {
        // grows with the text size, so the prompt is not cut at Extra Large
        SearchField(prompt: String(localized: "Search apps"), text: $model.query).frame(width: 240 * max(1, TextScale.shared.value))
    }

    @ViewBuilder private var appList: some View {
        if model.apps == nil {
            LoadingState(text: String(localized: "Listing your apps…"))
        } else {
            let shown = model.shown
            ScrollView {
                LazyVStack(spacing: 4) {
                    ForEach(shown, id: \.path.string) { app in appRow(app) }
                    if shown.isEmpty {
                        EmptyState(symbol: "magnifyingglass", title: String(localized: "No matches"),
                                   message: String(localized: "No app matches “\(model.query)”."))
                    }
                }
                .padding(8)
            }
            .brightScroller()
            .glassPanel()
            .quickLookList()
        }
    }

    /// The bundle id (or that the app is open); for two apps of one name, also where each
    /// is and its version.
    static func subtitle(_ app: JSON) -> String {
        let open = app.running.bool ? String(localized: "Open now: quit it before uninstalling") : nil
        guard app.twin.bool else { return open ?? app.bundle_id.string ?? "" }
        let place = ((app.path.string ?? "") as NSString).abbreviatingWithTildeInPath
        return [open, place, app.version.string].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }

    /// Two apps of one name are told apart by their bundles' file names ("Codex" and
    /// "Codex Beta" both showing as "Codex").
    static func title(_ app: JSON) -> String {
        guard app.twin.bool, let path = app.path.string else { return app.name.string ?? "?" }
        return ((path as NSString).lastPathComponent as NSString).deletingPathExtension
    }

    private func appRow(_ app: JSON) -> some View {
        let path = app.path.string ?? ""
        let on = model.chosen.contains(path)
        return HStack(spacing: 12) {
            Image(systemName: on ? "checkmark.circle.fill" : "circle").font(.app(17))
            Image(nsImage: fileIcon(path)).resizable().frame(width: 34, height: 34)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: Self.title(app)).font(.app(14, weight: .medium))
                Text(verbatim: Self.subtitle(app))
                    .font(.app(12)).foregroundStyle(app.running.bool ? Color.warn : .dim)
            }
            Spacer()
            if app.running.bool, let id = app.bundle_id.string {
                Button(String(localized: "Quit")) { model.quit(id) }
                    .buttonStyle(.pill)
                    .help(String(localized: "Quit \(Self.title(app)) so it can be uninstalled"))
            }
            Text(verbatim: model.size(of: app).map { bytes($0) } ?? "…").monospacedDigit()
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 12).fill(.white.opacity(on ? 0.12 : 0)))
        .checkRow(on) { if on { model.chosen.remove(path) } else { model.chosen.insert(path) } }
        .peekable(path)
        .contextMenu { FileMenu(path: path) }
    }

    private var bar: some View {
        ActionBar(shown: !(picks.phase == .idle && model.chosen.isEmpty)) {
            if picks.phase == .review || picks.phase == .done {
                Button(String(localized: "Start Over")) { model.startOver() }.buttonStyle(.pill)
            } else if picks.phase == .idle, !model.chosen.isEmpty {
                let total = model.chosen.compactMap { model.size(at: $0) }.reduce(0, +)
                Text(verbatim: bytes(total)).font(.app(17, weight: .semibold)).monospacedDigit()
            }
        } center: {
            switch picks.phase {
            case .idle:
                if model.hiddenChosen > 0 {
                    BigButton(title: String(localized: "Show selected items")) { model.query = "" }
                } else if !model.chosen.isEmpty {
                    BigButton(title: String(localized: "Review"), returnKey: true) { model.review() }
                }
            case .finding, .acting: BigButton(title: "", busy: true) {}
            case .review:
                if picks.hiddenCount > 0 {
                    BigButton(title: String(localized: "Show selected items")) { picks.showSelected() }
                } else {
                    BigButton(title: String(localized: "Move to Trash")) {
                        pending = picks.beginReview()
                    }.disabled(picks.selected.isEmpty)
                }
            case .done: EmptyView()
            }
        } trailing: {
            if picks.phase == .finding {
                Button(String(localized: "Stop")) { picks.stop() }.buttonStyle(.pill).keyboardShortcut(.cancelAction)
            } else if picks.phase == .review {
                Text(verbatim: bytes(picks.selectedBytes)).font(.app(17, weight: .semibold)).monospacedDigit()
            }
        }
    }
}
