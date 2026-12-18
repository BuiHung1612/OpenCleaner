import QuickLook
import SwiftUI

/// Listed folders the user opened (at any depth), their children (from the engine), and
/// the children kept ticked. A ticked folder missing from `ticked` goes whole; present,
/// only those children go. Only ticked folders that are partly ticked have an entry.
struct Parts {
    var open: Set<String> = []
    var children: [String: [JSON]] = [:]
    var ticked: [String: Set<String>] = [:]

    /// A plain folder (not an app or another package) can be opened.
    /// Remembered for 30 seconds: rows ask on every redraw, and each ask is two file-system
    /// calls on the main thread. Short, because cleaning removes folders and other apps make them.
    static func canOpen(_ path: String) -> Bool {
        canOpenLock.lock()
        if let hit = canOpenMemo[path], Date().timeIntervalSince(hit.at) < 30 { canOpenLock.unlock(); return hit.answer }
        canOpenLock.unlock()
        var dir: ObjCBool = false
        let answer = FileManager.default.fileExists(atPath: path, isDirectory: &dir) && dir.boolValue
            && !NSWorkspace.shared.isFilePackage(atPath: path)
        canOpenLock.lock()
        if canOpenMemo.count > 20_000 { canOpenMemo.removeAll() }
        canOpenMemo[path] = (answer, Date())
        canOpenLock.unlock()
        return answer
    }
    private static let canOpenLock = NSLock()
    nonisolated(unsafe) private static var canOpenMemo: [String: (answer: Bool, at: Date)] = [:]

    private func kids(_ folder: String) -> [String] { (children[folder] ?? []).compactMap(\.path.string) }

    /// Bytes going from `folder`: its own size when whole, else what goes of its ticked children.
    func bytes(_ folder: String, whole: Double) -> Double {
        guard isPartial(folder) else { return whole }
        return (children[folder] ?? []).filter { isTicked($0.path.string ?? "", in: folder) }
            .map { bytes($0.path.string ?? "", whole: $0.size.double ?? 0) }.reduce(0, +)
    }

    /// Some of what is inside `folder`, at any depth, is unticked.
    func isPartial(_ folder: String) -> Bool {
        ticked[folder] != nil || ticked.keys.contains { $0.hasPrefix(folder + "/") }
    }

    func isTicked(_ child: String, in folder: String) -> Bool { ticked[folder]?.contains(child) ?? true }

    /// Ticks or unticks `item` (with all it holds), somewhere inside the listed folder
    /// `root`, which is ticked or not (`rootOn`). False when nothing of `root` is left
    /// ticked: the caller unticks `root` itself.
    mutating func toggle(_ item: String, root: String, rootOn: Bool) -> Bool {
        guard item.hasPrefix(root + "/") else { return rootOn }
        // the folders from root down to item's parent, and the next step from each
        var chain = [root]
        for name in item.dropFirst(root.count + 1).split(separator: "/").dropLast() {
            chain.append(chain[chain.count - 1] + "/" + name)
        }
        let steps = Array(chain.dropFirst()) + [item]
        var on = rootOn
        for (folder, next) in zip(chain, steps) { on = on && isTicked(next, in: folder) }
        whole(item)
        if on {
            // untick it; a folder left with nothing ticked is unticked in turn
            for (folder, next) in zip(chain, steps).reversed() {
                var t = ticked[folder] ?? Set(kids(folder))
                t.remove(next)
                if !t.isEmpty {
                    ticked[folder] = t
                    return true
                }
                whole(folder)
            }
            return false
        }
        // tick it, and the way down to it: a folder that was off gets this one only
        on = rootOn
        for (folder, next) in zip(chain, steps) {
            let wasOn = on
            on = on && isTicked(next, in: folder)
            var t = wasOn ? ticked[folder] ?? Set(kids(folder)) : []
            t.insert(next)
            ticked[folder] = t == Set(kids(folder)) ? nil : t
        }
        return true
    }

    /// `folder` goes whole (or not at all): forget the ticks inside it.
    mutating func whole(_ folder: String) {
        ticked = ticked.filter { $0.key != folder && !$0.key.hasPrefix(folder + "/") }
    }

    /// What goes of a partly ticked `folder`: the deepest fully ticked items inside it.
    func leaves(_ folder: String) -> [String] {
        kids(folder).filter { isTicked($0, in: folder) }.flatMap { isPartial($0) ? leaves($0) : [$0] }
    }

    /// Opens or closes `parent`; the first time, `loaded` receives its children.
    mutating func toggleOpen(_ parent: String, loaded: @escaping @MainActor ([JSON]) -> Void) {
        if open.contains(parent) {
            open.remove(parent)
            return
        }
        open.insert(parent)
        guard children[parent] == nil else { return }
        Task { @MainActor in
            var entries: [JSON] = []
            for await event in Engine.run(["op": "space", "path": parent]) where event.event.string == "space" {
                entries = event.entries.array
            }
            loaded(entries)
        }
    }

    /// The `parts` argument of a remove/clean request, for the listed folders in `chosen`
    /// that go in part.
    func request(_ chosen: some Sequence<String>) -> [String: [String]] {
        Dictionary(chosen.filter(isPartial).map { ($0, leaves($0)) }, uniquingKeysWith: { a, _ in a })
    }
}

/// The chevron that opens a folder row.
struct OpenButton: View {
    let open: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "chevron.right")
                .rotationEffect(.degrees(open ? 90 : 0))
                .frame(width: 22, height: 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(String(localized: "Show items"))
        .accessibilityLabel(String(localized: "Show items"))
        .accessibilityValue(open ? String(localized: "Open") : "")
    }
}

/// The children of an opened folder, with a checkbox at every depth.
struct PartRows: View {
    let parent: String
    let parts: Parts
    /// the folder itself is ticked (whole or in part)
    let parentOn: Bool
    let toggle: (String) -> Void
    let open: (String) -> Void

    var body: some View {
        if let kids = parts.children[parent] {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(kids, id: \.path.string) { child in row(child) }
                if kids.isEmpty { Text("Empty").font(.app(12)).foregroundStyle(.dim).padding(8) }
            }
        } else {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Loading…").font(.app(12)).foregroundStyle(.dim)
            }
            .padding(8)
        }
    }

    private func row(_ child: JSON) -> some View {
        let path = child.path.string ?? ""
        let on = parentOn && parts.isTicked(path, in: parent)
        let partial = on && parts.isPartial(path)
        let opened = parts.open.contains(path)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: partial ? "minus.circle.fill" : on ? "checkmark.circle.fill" : "circle").font(.app(14))
                Image(nsImage: fileIcon(path)).resizable().frame(width: 18, height: 18)
                Text(verbatim: child.name.string ?? URL(fileURLWithPath: path).lastPathComponent)
                    .font(.app(12)).lineLimit(1).truncationMode(.middle).help(path)
                Spacer()
                Text(verbatim: sizeText(child.size.double ?? 0, selected: parts.bytes(path, whole: child.size.double ?? 0), partial: partial))
                    .font(.app(12)).monospacedDigit().foregroundStyle(.dim)
                if child.is_dir.bool && Parts.canOpen(path) {
                    OpenButton(open: opened) { open(path) }
                } else {
                    Color.clear.frame(width: 22, height: 1)
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 4)
            .checkRow(on, partial: partial) { toggle(path) }
            .peekable(path)
            .contextMenu { FileMenu(path: path) }
            if opened {
                PartRows(parent: path, parts: parts, parentOn: on, toggle: toggle, open: open)
                    .padding(.leading, 24)
            }
        }
    }
}

/// Every preview belongs to the list presenting it. Neither pointer movement nor
/// a key sent to a different window can leave an implicit preview target behind.
extension EnvironmentValues {
    @Entry var filePreview: Binding<URL?>? = nil
    @Entry fileprivate var rowPreviewURL: URL? = nil
}

enum ReviewRowKey: Equatable {
    case toggle, open, preview

    static func resolve(_ key: KeyEquivalent, modifiers: EventModifiers, focused: Bool,
                        editing: Bool, presentingPreview: Bool, canSelect: Bool,
                        canOpen: Bool, canPreview: Bool) -> Self? {
        guard focused, !editing, !presentingPreview else { return nil }
        let modifiers = modifiers.subtracting(.capsLock)
        if key == .space, modifiers.isEmpty, canSelect { return .toggle }
        if key == .return, modifiers.isEmpty, canOpen { return .open }
        if key.character.lowercased() == "y", modifiers == .command, canPreview { return .preview }
        return nil
    }

    static func previewURL(_ path: String) -> URL? {
        guard path.hasPrefix("/"), path != "/", !path.contains("\0") else { return nil }
        // Do not stat every row on the UI thread just to construct a URL.
        return URL(filePath: path, directoryHint: .inferFromPath)
    }
}

/// One focus stop for the row itself. Buttons inside it keep their own focus and
/// action. Space only changes a checkmark; a key repeat never changes it again.
struct ReviewRowFocus: ViewModifier {
    let toggle: (() -> Void)?
    var open: (() -> Void)? = nil
    var click: (() -> Void)?
    @Environment(\.isEnabled) private var enabled
    @Environment(\.filePreview) private var preview
    @Environment(\.rowPreviewURL) private var url
    @FocusState private var focused: Bool

    func body(content: Content) -> some View {
        let canPreview = preview != nil && url != nil
        clickTarget(content)
            .focusable(enabled && (toggle != nil || open != nil || canPreview))
            .focused($focused)
            .focusEffectDisabled()
            .overlay {
                if focused {
                    RoundedRectangle(cornerRadius: 8).strokeBorder(.white, lineWidth: 2)
                        .shadow(color: .black, radius: 1).allowsHitTesting(false).accessibilityHidden(true)
                }
            }
            .onKeyPress(keys: [.space, .return, "y", "Y"], phases: .down) { key in
                guard enabled, let command = ReviewRowKey.resolve(key.key, modifiers: key.modifiers,
                    focused: focused, editing: NSApp?.keyWindow?.firstResponder is NSText,
                    presentingPreview: preview?.wrappedValue != nil, canSelect: toggle != nil,
                    canOpen: open != nil, canPreview: canPreview) else { return .ignored }
                switch command {
                case .toggle: toggle?()
                case .open: open?()
                case .preview: preview?.wrappedValue = url
                }
                return .handled
            }
    }

    @ViewBuilder private func clickTarget(_ content: Content) -> some View {
        if let click {
            content.contentShape(Rectangle()).onTapGesture { focused = true; click() }
        } else {
            content
        }
    }
}

/// Context menu of a real file row. Show the focused-row shortcut without
/// registering it as a window-wide key equivalent.
struct FileMenu: View {
    let path: String
    @Environment(\.filePreview) private var preview

    var body: some View {
        if let url = ReviewRowKey.previewURL(path) {
            Button(String(localized: "Show in Finder")) { reveal(path) }
            if let preview {
                Button(String(localized: "Quick Look (⌘Y)")) { preview.wrappedValue = url }
            }
        }
    }
}

private struct QuickLookList: ViewModifier {
    @State private var url: URL?

    func body(content: Content) -> some View {
        content
            .environment(\.filePreview, $url)
            .quickLookPreview($url)
            .onDisappear { url = nil }
    }
}

private struct RowPreviewAction: ViewModifier {
    @Environment(\.filePreview) private var preview
    @Environment(\.rowPreviewURL) private var url

    func body(content: Content) -> some View {
        content.accessibilityActions {
            if let preview, let url {
                Button(String(localized: "Quick Look")) { preview.wrappedValue = url }
            }
        }
    }
}

extension View {
    func quickLookList() -> some View { modifier(QuickLookList()) }

    /// Preview eligibility is local to this row's keyboard/VoiceOver controls.
    /// Hover remains available to charts and tooltips, but never assigns focus.
    func peekable(_ path: String) -> some View {
        environment(\.rowPreviewURL, ReviewRowKey.previewURL(path))
    }

    func rowPreviewAction() -> some View { modifier(RowPreviewAction()) }

    @ViewBuilder func rowDefaultAction(_ action: (() -> Void)?) -> some View {
        if let action { accessibilityAction(.default, action) } else { self }
    }
}

/// Search and sort of a review list. Rows carry no dates, so size and name only.
struct ListFilter {
    enum Sort { case size, name }
    var query = ""
    var sort = Sort.size

    func matches(_ texts: String...) -> Bool {
        if query.isEmpty { return true }  // the common case: no per-row trimming or allocation
        let q = query.trimmingCharacters(in: .whitespaces)
        return q.isEmpty || texts.contains { $0.localizedCaseInsensitiveContains(q) }
    }

    /// Biggest first, or by name the way Finder orders them.
    func sorted<T>(_ rows: [T], name: (T) -> String, size: (T) -> Double) -> [T] {
        switch sort {
        case .size: rows.sorted { size($0) > size($1) }
        case .name:  // names built once per row, not once per comparison
            rows.map { (name($0), $0) }.sorted { $0.0.localizedStandardCompare($1.0) == .orderedAscending }.map(\.1)
        }
    }
}

/// The glass search capsule. ⌘F puts the cursor in it (one is on screen at a time).
struct SearchField: View {
    let prompt: String
    @Binding var text: String
    @FocusState private var focused: Bool

    var body: some View {
        HStack {
            Image(systemName: "magnifyingglass").foregroundStyle(.dim)
            ZStack(alignment: .leading) {
                if text.isEmpty { Text(verbatim: prompt).foregroundStyle(.dim).allowsHitTesting(false).accessibilityHidden(true) }
                TextField("", text: $text).textFieldStyle(.plain)
                    .focused($focused)
                    .accessibilityLabel(prompt)
                    // Esc in the field clears the search first
                    .onExitCommand { if text.isEmpty { focused = false } else { text = "" } }
            }
            .font(.app(14))
        }
        .padding(.horizontal, 14).padding(.vertical, 8)
        .glassEffect(.clear.tint(.white.opacity(0.07)), in: .capsule)
        // a click anywhere on the capsule puts the cursor in the field
        .contentShape(.capsule)
        .onTapGesture { focused = true }
        .background {
            Button { focused = true } label: { EmptyView() }
                .keyboardShortcut("f", modifiers: .command)
                .opacity(0)
                .accessibilityHidden(true)
        }
    }
}

/// Ticks every row shown (or unticks them). Rows the app left unticked on purpose are only
/// ticked after a warning that says what they may hold.
struct SelectAllButton: View {
    /// every row shown is ticked
    let allOn: Bool
    /// rows shown that were left unticked on purpose (they may hold data still in use)
    let risky: Int
    let select: () -> Void
    let deselect: () -> Void
    @State private var asking = false

    var body: some View {
        Button(allOn ? String(localized: "Deselect All") : String(localized: "Select All")) {
            if allOn { deselect() } else if risky > 0 { asking = true } else { select() }
        }
        .buttonStyle(.pill)
        .fixedSize()
        .confirmationDialog(String(localized: "Select everything shown?"), isPresented: $asking) {
            Button(String(localized: "Select All"), role: .destructive) { select() }
            Button(String(localized: "Cancel"), role: .cancel) {}
        } message: {
            Text("\(risky) of these were left unticked on purpose: they may hold settings, history, sign-ins or data an app still uses, or be something OpenCleaner does not recognize. Review them before you remove them. Items moved to the Trash can be put back; items deleted outright cannot.")
        }
    }
}

/// A compact group filter; long lists use the native menu instead of horizontal scrolling.
struct GroupFilter: View {
    struct Option: Identifiable {
        let id: String
        let title: String
        let count: Int
        let bytes: Double
    }
    let options: [Option]
    /// nil: every section
    @Binding var only: String?

    var body: some View {
        if options.count > 1 {
            Menu {
                Picker(String(localized: "Filter by group"), selection: $only) {
                    Text("All groups").tag(nil as String?)
                    ForEach(options) { option in
                        Text(verbatim: "\(option.title) · \(option.count)" + (option.bytes > 0 ? " · \(shortBytes(option.bytes))" : ""))
                            .tag(Optional(option.id))
                    }
                }
                .pickerStyle(.inline)
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "line.3.horizontal.decrease")
                    Text(verbatim: options.first { $0.id == only }?.title ?? String(localized: "All groups"))
                        .lineLimit(1).truncationMode(.middle)
                    Image(systemName: "chevron.down").font(.app(10, weight: .semibold))
                }
                .accessibilityElement(children: .combine)
            }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .buttonStyle(.pill)
            .frame(maxWidth: 360, alignment: .leading)
            .help(String(localized: "Filter by group"))
            .accessibilityLabel(String(localized: "Filter by group"))
            .accessibilityValue(options.first { $0.id == only }?.title ?? String(localized: "All groups"))
        }
    }
}

/// Search field and sort menu above a review list.
struct FilterBar: View {
    @Binding var filter: ListFilter

    var body: some View {
        HStack(spacing: 10) {
            SearchField(prompt: String(localized: "Search by name or path"), text: $filter.query)
            Menu {
                Picker(String(localized: "Sort by"), selection: $filter.sort) {
                    Text("Size").tag(ListFilter.Sort.size)
                    Text("Name").tag(ListFilter.Sort.name)
                }
                .pickerStyle(.inline)
            } label: {
                Label(filter.sort == .size ? String(localized: "Size") : String(localized: "Name"), systemImage: "arrow.up.arrow.down")
            }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .buttonStyle(.pill)
            .fixedSize()
        }
    }
}
