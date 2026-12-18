import AppKit
import Darwin
import DiskArbitration
import SwiftUI
import os

struct Volume: Identifiable {
    let url: URL
    let name: String
    let total: Double
    let free: Double
    var id: String { url.path }
    var isStartup: Bool { url.path == "/" }
    var used: Double { total - free }

    /// The innermost volume `path` is on ("/Volumes/X" before "/").
    static func holding(_ path: String, in volumes: [Volume]) -> Volume? {
        volumes.filter { v in
            let root = v.url.path
            return path == root || path.hasPrefix(root.hasSuffix("/") ? root : root + "/")
        }
        .max { $0.url.path.count < $1.url.path.count }
    }

    static func all() -> [Volume] {
        let keys: [URLResourceKey] = [.volumeNameKey]
        let urls = FileManager.default.mountedVolumeURLs(includingResourceValuesForKeys: keys, options: [.skipHiddenVolumes]) ?? []
        let session = DASessionCreate(kCFAllocatorDefault)
        return urls.compactMap { url in
            // Match the Dashboard's immediately available bytes, without purgeable space.
            let path = url.path == "/" ? "/System/Volumes/Data" : url.path
            var stat = statfs()
            guard !isDiskImage(url, session), statfs(path, &stat) == 0, stat.f_blocks > 0 else { return nil }
            let name = try? url.resourceValues(forKeys: Set(keys)).volumeName
            return Volume(url: url, name: name ?? url.lastPathComponent,
                          total: Double(stat.f_blocks) * Double(stat.f_bsize), free: Double(stat.f_bavail) * Double(stat.f_bsize))
        }
    }
}

/// A mounted .dmg (an installer, say): a file on another disk, not a disk to clean.
private func isDiskImage(_ url: URL, _ session: DASession?) -> Bool {
    guard let session, let disk = DADiskCreateFromVolumePath(kCFAllocatorDefault, session, url as CFURL),
          let info = DADiskCopyDescription(disk) as? [CFString: Any] else { return false }
    return info[kDADiskDescriptionDeviceModelKey] as? String == "Disk Image"
}

/// Parsed once per snapshot, before publishing to the observable model.
struct SpaceEntry: Sendable, Identifiable {
    let path: String
    let name: String
    let size: Double
    /// Unrounded byte count from the scan; Double is only for the map.
    let measuredBytes: UInt64?
    let isDir: Bool
    let selectable: Bool
    let trashToken: String?
    let cleanable: Bool
    let scanStatus: String?
    /// The many smaller files of the folder as one row: no file of its own, never opened.
    let rest: Bool
    /// Some of it was refused for lack of permission (Full Disk Access may add to it).
    let denied: Bool
    /// A row the app made up to explain part of the disk (no folder behind it).
    let symbol: String?
    let note: String?
    var id: String { rest ? path + "\u{0}smaller" : path }
    /// Rows that stand for no file or folder of their own: never opened, previewed or listed.
    var inert: Bool { rest || symbol != nil }

    init(_ json: JSON) {
        path = json.path.string ?? ""
        rest = json.rest.bool
        denied = json.denied.bool
        symbol = nil
        note = nil
        name = rest ? String(localized: "\(Int(json.files.double ?? 0)) smaller files") : json.displayName
        measuredBytes = json.size.string.flatMap(UInt64.init)
        size = json.size.double ?? 0
        isDir = json.is_dir.bool
        trashToken = json.trash_token.string
        selectable = json.selectable.bool && trashToken != nil
        cleanable = json.cleanable.bool
        scanStatus = json.scan_status.string
    }

    /// A made-up row (see `symbol`) or a copy of `base` with another size and a note.
    init(name: String, size: Double, symbol: String? = nil, note: String, like base: SpaceEntry? = nil) {
        path = base?.path ?? "\u{0}" + name
        self.name = name
        self.size = size
        measuredBytes = nil
        isDir = false
        selectable = false
        trashToken = nil
        cleanable = false
        scanStatus = "complete"
        rest = false
        denied = false
        self.symbol = symbol
        self.note = note
    }
}

/// What the startup disk's remainder ("System & other") is made of, as far as the system says.
enum DiskRemainder {
    /// Space macOS gives back when something needs it (local Time Machine snapshots, caches,
    /// iCloud copies): counted as used, but not by any folder.
    static func purgeable() -> Double {
        let keys: Set<URLResourceKey> = [.volumeAvailableCapacityForImportantUsageKey, .volumeAvailableCapacityKey]
        guard let v = try? URL(fileURLWithPath: "/System/Volumes/Data").resourceValues(forKeys: keys),
              let important = v.volumeAvailableCapacityForImportantUsage, let free = v.volumeAvailableCapacity
        else { return 0 }
        return max(0, Double(important) - Double(free))
    }

    /// Local Time Machine snapshots (`tmutil`); 0 when none or it does not answer in time.
    static func snapshots() -> Int {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/tmutil")
        p.arguments = ["listlocalsnapshots", "/"]
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        guard (try? p.run()) != nil else { return 0 }
        // read to the end first (a full pipe would block the child); terminate on timeout
        let timer = DispatchWorkItem { p.terminate() }
        DispatchQueue.global().asyncAfter(deadline: .now() + 3, execute: timer)
        let data = out.fileHandleForReading.readDataToEndOfFile()
        timer.cancel()
        p.waitUntilExit()
        guard p.terminationReason == .exit else { return 0 }
        let text = String(data: data, encoding: .utf8) ?? ""
        return text.split(separator: "\n").filter { $0.hasPrefix("com.apple.TimeMachine.") }.count
    }

    /// Replaces the engine's "System & other" row by "Purgeable" and what is left of it.
    static func split(_ entries: [SpaceEntry]) -> [SpaceEntry] {
        guard let i = entries.firstIndex(where: { $0.path == "/" && !$0.selectable && !$0.isDir && !$0.inert }) else { return entries }
        let rest = entries[i]
        let purgeable = min(purgeable(), rest.size)
        var out = entries
        var rows: [SpaceEntry] = []
        if purgeable >= 100_000_000 {
            let n = snapshots()
            let note = n > 0
                ? String(localized: "macOS frees this when it needs room. Includes \(n) local Time Machine snapshots.")
                : String(localized: "macOS frees this when it needs room: local snapshots, caches and iCloud copies.")
            rows.append(SpaceEntry(name: String(localized: "Purgeable"), size: purgeable, symbol: "arrow.3.trianglepath", note: note))
        }
        rows.append(SpaceEntry(name: rest.name, size: rest.size - purgeable,
                               note: String(localized: "Not in any folder above: other volumes of the disk, and what could not be read."),
                               like: rest))
        out.replaceSubrange(i...i, with: rows)
        return out.sorted { $0.size > $1.size }
    }
}

struct SpaceSnapshot {
    let json: JSON
    let entries: [SpaceEntry]
    let bubbles: [BubbleItem]

    init(_ json: JSON, live: Bool) {
        self.json = json
        let all = json.entries.raw as? [Any] ?? []
        let parsed = (live ? all.prefix(150) : all[...]).map { SpaceEntry(JSON($0)) }
        // the startup disk's overview, once complete (a live one has no remainder yet)
        entries = !live && json.overview.bool ? DiskRemainder.split(parsed) : parsed
        bubbles = BubbleItem.from(entries)
    }

    static func prepare(_ json: JSON, live: Bool = false) async -> SpaceSnapshot {
        await Task.detached(priority: .utility) { SpaceSnapshot(json, live: live) }.value
    }
}

/// Lives as long as the window, so results and the sidebar badge survive switching modules.
@MainActor @Observable
final class SpaceLensModel {
    var volumes: [Volume] = []
    var volume: Volume?
    /// folders opened so far; `nil` is the startup disk overview
    var stack: [String?] = []
    private(set) var selection: [String: String] = [:]
    var error: String?
    /// After a move to the Trash: how many items went.
    var trashed = 0
    private(set) var undoItems: [TrashReceipt] = []
    var trashError: String?
    private(set) var permissionHelp: [MacPermissionArea] = []
    private(set) var removing = false
    private(set) var checkingRemoval = false
    private var checkedReviewID: UUID?
    private(set) var trashProcessed = 0
    private(set) var trashTotal = 0
    private(set) var isLoading = false
    @ObservationIgnored private var active = true
    @ObservationIgnored private var job: Task<Void, Never>?
    @ObservationIgnored private var generation = UUID()
    @ObservationIgnored private var navigationUntil: ContinuousClock.Instant?
    /// Live results redraw the whole page: at most one every 250 ms.
    @ObservationIgnored private var lastProgress: ContinuousClock.Instant?
    func refreshVolumes() async {
        let fresh = await Task.detached(priority: .userInitiated) { Volume.all() }.value
        volumes = fresh
        if let id = volume?.id { volume = fresh.first { $0.id == id } ?? volume }
    }
    private var cache: [String: SpaceSnapshot] = [:]
    private var scannedAt: [String: Date] = [:]
    /// Older results shown while a new scan verifies their sizes.
    private var stale: [String: Date] = [:]
    /// keys whose `cache` entry is a scan still in progress (sizes are still growing)
    private var live: Set<String> = []

    var current: JSON? { stack.last.map { cache[$0 ?? ""]?.json } ?? nil }
    /// When the shown results were really taken, if they are an older scan being refreshed.
    var staleDate: Date? { stack.last.map { stale[$0 ?? ""] } ?? nil }
    var isLive: Bool { stack.last.map { live.contains($0 ?? "") } ?? false }
    // Cached arrays: reads during layout/hover do no parsing, sorting, or totaling.
    var entries: [SpaceEntry] { stack.last.flatMap { cache[$0 ?? ""]?.entries } ?? [] }
    var bubbles: [BubbleItem] { stack.last.flatMap { cache[$0 ?? ""]?.bubbles } ?? [] }
    var selectedSize: Double {
        entries.filter { entry in
            selection[entry.path] != nil && selection[entry.path] == entry.trashToken
        }.map(\.size).reduce(0, +)
    }

    func scan(_ v: Volume) {
        guard !removing else { return }
        volume = v
        stack = []
        open(v.isStartup ? nil : v.url.path)
    }

    /// A folder dropped on the page, shown on the volume it lives on (Back leaves it).
    func openDropped(_ path: String) {
        guard !removing else { return }
        volume = Volume.holding(path, in: volumes) ?? volumes.first(where: \.isStartup)
        stack = []
        open(path)
    }

    func open(_ path: String?) {
        guard !removing else { return }
        stack.append(path)
        selection = [:]
        trashed = 0
        trashError = nil
        permissionHelp = []
        load(path)
    }

    func back() {
        guard !removing, !stack.isEmpty, beginNavigation() else { return }
        cancelScan()
        stack.removeLast()
        selection = [:]
        trashed = 0
        trashError = nil
        permissionHelp = []
        if stack.isEmpty {
            volume = nil
            Task { await refreshVolumes() }
        } else { load(stack.last ?? nil) }
    }

    func startOver() {
        guard !removing, beginNavigation() else { return }
        cancelScan()
        stack = []
        volume = nil
        selection = [:]
        Task { await refreshVolumes() }
    }

    func scanAgain() {
        guard active, !removing, !stack.isEmpty, beginNavigation() else { return }
        Task { await refreshVolumes() }
        load(stack.last ?? nil, force: true)
    }

    private func beginNavigation() -> Bool {
        let now = ContinuousClock.now
        guard navigationUntil.map({ now >= $0 }) ?? true else { return false }
        // Absorb a double click without locking navigation for the duration of a scan.
        navigationUntil = now.advanced(by: .milliseconds(200))
        return true
    }

    private func cancelScan() {
        job?.cancel()
        job = nil
        generation = UUID()
        checkedReviewID = nil
        for key in live { cache[key] = nil }
        live = []
        isLoading = false
    }

    func pause() {
        active = false
        cancelScan()
    }

    func resume() async {
        guard !Task.isCancelled else { return }
        active = true
        await refreshIfVisible()
    }

    func refreshIfVisible() async {
        guard active, !removing, !Task.isCancelled else { return }
        await refreshVolumes()
        guard active, !removing, !Task.isCancelled, !stack.isEmpty else { return }
        load(stack.last ?? nil)
    }

    func load(_ path: String?, force: Bool = false) {
        guard active, !removing else { return }
        let interval = PerformanceTrace.signposter.beginInterval("SpaceLens.load", id: PerformanceTrace.signposter.makeSignpostID())
        let key = path ?? ""
        cancelScan()
        let token = generation
        if force { cache[key] = nil; stale[key] = nil }
        error = nil
        stale[key] = cache[key] == nil ? nil : scannedAt[key]
        isLoading = true
        job = Task {
            defer { PerformanceTrace.signposter.endInterval("SpaceLens.load", interval) }
            do {
                var result = JSON(nil)
                let request: [String: Any] = key.isEmpty ? ["op": "space"] : ["op": "space", "path": key]
                for await event in Engine.run(request, latestOnly: true) {
                    guard generation == token, !Task.isCancelled else { return }
                    switch event.event.string {
                    case "progress" where cache[key] == nil || live.contains(key):
                        let now = ContinuousClock.now
                        if let last = lastProgress, now - last < .milliseconds(250) { continue }
                        lastProgress = now
                        let snapshot = await SpaceSnapshot.prepare(event, live: true)
                        guard generation == token, !Task.isCancelled else { return }
                        cache[key] = snapshot
                        live.insert(key)
                    case "space": result = event
                    case "error": throw EngineFailure(errorDescription: event.error.string)
                    default: break
                    }
                }
                guard generation == token, !Task.isCancelled else { return }
                if let message = result.error.string { throw EngineFailure(errorDescription: message) }
                guard result.raw != nil else { throw EngineFailure(errorDescription: String(localized: "The scan did not finish.")) }
                let snapshot = await SpaceSnapshot.prepare(result)
                guard generation == token, !Task.isCancelled else { return }
                cache[key] = snapshot
                if !selection.isEmpty {
                    var retained: [String: String] = [:]
                    for entry in snapshot.entries {
                        if let token = entry.trashToken, selection[entry.path] == token {
                            retained[entry.path] = token
                        }
                    }
                    selection = retained
                }
                scannedAt[key] = Date()
                stale[key] = nil
                live.remove(key)
                isLoading = false
            } catch {
                guard generation == token, !Task.isCancelled else { return }
                live.remove(key)
                cache[key] = nil
                stale[key] = nil
                selection = [:]
                self.error = error.localizedDescription
                isLoading = false
            }
        }
    }

    func exclusionsChanged() {
        cancelScan()
        cache = [:]
        scannedAt = [:]
        stale = [:]
        live = []
        selection = [:]
        error = nil
        if active && !removing && !stack.isEmpty { load(stack.last ?? nil, force: true) }
    }

    func toggle(_ entry: SpaceEntry) {
        guard !removing, !isLoading, entry.selectable, let token = entry.trashToken else { return }
        checkedReviewID = nil
        selection[entry.path] = selection[entry.path] == token ? nil : token
        trashError = nil
        permissionHelp = []
    }

    /// Read-only preflight. Even an entirely blocked selection has an explanation to review.
    func checkRemoval() async -> SpaceTrashReview? {
        guard active, !removing, !checkingRemoval, !isLoading, !selection.isEmpty else { return nil }
        let reviewed = selection
        let scan = generation
        let checkingID = UUID()
        checkedReviewID = checkingID
        checkingRemoval = true
        trashError = nil
        permissionHelp = []
        defer { checkingRemoval = false }
        let snapshot = entries
        let (candidate, failure) = await Task.detached(priority: .userInitiated) {
            let items = reviewed.sorted { $0.key < $1.key }.map { ["path": $0.key, "trash_token": $0.value] }
            let reply = await Engine.ask(["op": "trash_check", "items": items])
            return (SpaceTrashReview(reply: reply, generation: scan, selection: reviewed, entries: snapshot), reply.error.string)
        }.value
        guard active, !Task.isCancelled, checkedReviewID == checkingID, generation == scan, selection == reviewed else { return nil }
        guard let review = candidate else {
            trashError = failure ?? String(localized: "The selected items could not be verified. Scan again before moving anything.")
            return nil
        }
        checkedReviewID = review.id
        return review
    }

    func isCurrent(_ review: SpaceTrashReview) -> Bool {
        active && !removing && !checkingRemoval && !isLoading && checkedReviewID == review.id
            && generation == review.generation && selection == review.selection
    }

    struct EngineFailure: LocalizedError {
        let errorDescription: String?
    }
    /// Selected items go through the engine so the reviewed identity and exclusions are
    /// checked by the same code on both platforms. A fake mover may be injected by tests.
    func removeSelected(_ review: SpaceTrashReview, moveToTrash: (@Sendable (String) -> Bool)? = nil) async {
        guard !review.ready.isEmpty else { return }
        guard isCurrent(review) else {
            if active && !removing {
                trashError = String(localized: "The scan or selection changed. Close this review and check again.")
            }
            return
        }
        let picks = review.ready.map { (key: $0.entry.path, value: $0.token) }
        checkedReviewID = nil
        cancelScan()
        removing = true
        var failed: [String] = []
        trashProcessed = 0
        trashTotal = picks.count
        trashed = 0
        undoItems = []
        trashError = nil
        permissionHelp = []
        if let moveToTrash {
            for (path, _) in picks {
                let moved = await withCheckedContinuation { reply in
                    DispatchQueue.global(qos: .userInitiated).async {
                        reply.resume(returning: moveToTrash(path))
                    }
                }
                if moved { trashed += 1 } else { failed.append((path as NSString).lastPathComponent) }
                trashProcessed += 1
            }
        } else {
            let items = picks.map { ["path": $0.key, "trash_token": $0.value] }
            var finished = false
            for await event in Engine.run(["op": "trash_paths", "items": items]) {
                switch event.event.string {
                case "trash_progress":
                    trashProcessed = Int(event.processed.double ?? 0)
                    trashed = Int(event.removed.double ?? 0)
                case "removed":
                    finished = true
                    failed = event.failures.strings
                    undoItems = TrashReceipt.parse(event.undo)
                    permissionHelp = MacPermissionArea.list(event.permission_hints)
                case "error":
                    if let error = event.error.string { failed.append(error) }
                default: break
                }
            }
            if !finished && failed.isEmpty {
                failed.append(String(localized: "The operation did not finish."))
            }
        }
        // Keep unchanged blocked items available for another review. Never restore a
        // selection cleared by an exclusion change while these moves were running.
        if selection == review.selection {
            selection = Dictionary(uniqueKeysWithValues: review.blocked.map { ($0.entry.path, $0.token) })
        }
        trashError = failed.isEmpty ? nil : String(localized: "Could not move to Trash: \(failed.joined(separator: ", "))")
        cache = [:]
        scannedAt = [:]
        stale = [:]
        live = []
        await refreshVolumes()
        removing = false
        if active { load(stack.last ?? nil, force: true) }
    }
}

/// The row or bubble under the pointer. Its own object, so hovering redraws the rows and
/// bubbles that read it, not the whole page.
@MainActor @Observable
final class Hover {
    var path: String?
}

struct SpaceLensPage: View {
    let model: SpaceLensModel
    @State private var hover = Hover()
    @State private var trashReview: SpaceTrashReview?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        VStack(spacing: 0) {
            if model.volume == nil {
                chooser
            } else {
                results
            }
        }
        .padding(.horizontal, Layout.side)
        .task { await model.resume() }
        .onDisappear { model.pause() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            // Coming back from a permission pane must not replace the visible consent
            // snapshot. “Check again” obtains a new review; the move always rechecks.
            guard trashReview == nil, !model.checkingRemoval else { return }
            Task { await model.refreshIfVisible() }
        }
        // a folder dragged in from Finder opens here
        .contentShape(Rectangle())
        .dropDestination(for: URL.self) { urls, _ in
            guard !model.removing else { return false }
            var dir: ObjCBool = false
            guard let url = urls.first, FileManager.default.fileExists(atPath: url.path, isDirectory: &dir), dir.boolValue else { return false }
            model.openDropped(url.path)
            return true
        }
        .sheet(item: $trashReview) { review in
            SpaceTrashReviewSheet(review: review, current: model.isCurrent(review), checking: model.checkingRemoval) {
                trashReview = nil
            } recheck: {
                Task {
                    let replacement = await model.checkRemoval()
                    // Cancel/Escape while checking must not reopen a dismissed sheet.
                    if trashReview?.id == review.id { trashReview = replacement }
                }
            } confirm: {
                trashReview = nil
                Task { await model.removeSelected(review) }
            }
        }
    }

    private var chooser: some View {
        ScrollView {
            VStack(spacing: 24) {
                Intro(module: .spaceLens, subtitle: String(localized: "See what takes up space on each drive as an interactive map, then send what you don't need to the Trash."))
                    .frame(maxHeight: 320)
                GlassEffectContainer(spacing: 16) {
                    AdaptiveCardGrid(minColumnWidth: 202 * max(1, TextScale.shared.value), preferredColumns: [4, 3, 2, 1]) {
                        ForEach(model.volumes) { v in
                            VolumeCard(volume: v) { model.scan(v) }
                        }
                    }
                }
            }
            .padding(.vertical, 24)
        }
        .brightScroller()
    }

    private var results: some View {
        VStack(spacing: 14) {
            HStack(spacing: 10) {
                Button { model.back() } label: { Label(String(localized: "Back"), systemImage: "chevron.left").labelStyle(.iconOnly) }
                    .buttonStyle(.pill)
                    .help(String(localized: "Back"))
                    .keyboardShortcut("[", modifiers: .command)
                Text(breadcrumb).font(.app(15, weight: .semibold)).lineLimit(1).truncationMode(.head)
                Spacer()
                // `force` drops only this page's copy: the engine scan still takes unchanged
                // folders from its FSEvents-checked directory cache (dircache.rs). A home
                // folder that is slow here is slow there too: its event history since the
                // oldest record (up to a day) can be too long to replay within the replay's
                // 10 s budget, and the cache then falls back to stat-ing every folder.
                Button {
                    model.scanAgain()
                } label: {
                    Label(String(localized: "Scan Again"), systemImage: "arrow.clockwise").labelStyle(.iconOnly)
                }
                .buttonStyle(.pill)
                .help(String(localized: "Scan Again"))
                Button(String(localized: "Start Over")) { model.startOver() }.buttonStyle(.pill)
            }
            .disabled(model.removing)
            .padding(.top, Layout.top)

            if model.removing {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Moving to Trash… \(model.trashProcessed) of \(model.trashTotal)")
                    ProgressView(value: Double(model.trashProcessed), total: Double(max(1, model.trashTotal)))
                }
                .font(.app(13)).padding(12).glassPanel(radius: 12)
            }
            if let failure = model.trashError {
                VStack(alignment: .leading, spacing: 8) {
                    ErrorBanner(message: failure)
                    if !model.permissionHelp.isEmpty {
                        HStack {
                            ForEach(model.permissionHelp) { MacPermissionButton(area: $0) }
                        }
                    }
                }
            }
            if model.trashed > 0 && !model.removing {
                VStack(alignment: .leading, spacing: 4) {
                    Text("\(model.trashed) items moved to the Trash.").font(.app(13, weight: .medium))
                    Text("Moving to Trash does not free space until it is emptied.")
                        .font(.app(13)).foregroundStyle(.dim)
                    TrashUndo(model.undoItems) { model.load(model.stack.last ?? nil, force: true) }
                        .id(model.undoItems)
                }
                .padding(.horizontal, 16).padding(.vertical, 10)
                .glassPanel(radius: 16)
            }

            if let date = model.staleDate, model.current != nil {
                RefreshBanner(date: date, error: model.error)
            } else if model.isLive {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small).brightScroller()
                    Text("Measuring… sizes keep growing until the scan finishes.")
                }
                .font(.app(12)).foregroundStyle(.dim)
                .padding(.horizontal, 14).padding(.vertical, 6)
                .glassEffect(.clear.tint(.white.opacity(0.07)), in: .capsule)
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            if let current = model.current {
                GeometryReader { g in
                    let wide = g.size.width >= 740 * max(1, TextScale.shared.value)
                    if wide {
                        HStack(spacing: 24) {
                            list.frame(width: min(420, g.size.width * 0.48))
                            chart(current).frame(maxWidth: .infinity, maxHeight: .infinity)
                        }
                    } else {
                        VStack(spacing: 10) {
                            // Prefer the file list on constrained windows; the chart remains
                            // available without forcing a minimum horizontal width.
                            chart(current).frame(height: min(170, g.size.height * 0.38))
                            list.frame(maxHeight: .infinity)
                        }
                    }
                }
                .id(currentKey)
                .transition(.opacity.combined(with: .scale(scale: 0.98)))
            } else if let error = model.error {
                ErrorBanner(message: error) { model.load(model.stack.last ?? nil, force: true) }
                Spacer()
            } else {
                LoadingState(text: String(localized: "Mapping your files. Large drives can take about a minute."))
            }

            bottomBar
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.25), value: currentKey)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.25), value: model.current == nil)
    }

    private func chart(_ current: JSON) -> some View {
        VStack(spacing: 8) {
            BubbleChart(items: model.bubbles, hover: hover) { e in
                if e.isDir { model.open(e.path) }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            if current.scan_status.string == "partial" {
                Text("Some folders could not be read fully; sizes are at least this big.")
                    .font(.app(12)).foregroundStyle(.dim)
                    .multilineTextAlignment(.center)
            }
        }
    }

    private var currentKey: String { model.stack.last.map { $0 ?? "/" } ?? "" }

    private var breadcrumb: String {
        guard let last = model.stack.last else { return "" }
        // the overview's "Home" row, opened, is titled the same
        if last == NSHomeDirectory() { return String(localized: "Home") }
        return last.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? model.volume?.name ?? "/"
    }

    private var list: some View {
        ScrollView {
            LazyVStack(spacing: 4) {
                // keyed by path: live scan events reorder and resize rows without replacing them
                ForEach(model.entries) { e in
                    EntryRow(
                        entry: e,
                        selected: model.selection[e.path] != nil && model.selection[e.path] == e.trashToken,
                        hover: hover,
                        allowsNavigation: !model.removing && !model.checkingRemoval,
                        allowsSelection: !model.isLoading && !model.removing && !model.checkingRemoval,
                        toggle: { model.toggle(e) },
                        open: { if e.isDir { model.open(e.path) } }
                    )
                }
            }
            .padding(8)
        }
        .brightScroller()
        .glassPanel()
        .quickLookList()
    }

    private var bottomBar: some View {
        ZStack(alignment: .leading) {
            if let v = model.volume {
                VStack(alignment: .leading, spacing: 6) {
                    Text(verbatim: "\(v.name): \(bytes(v.used)) / \(bytes(v.total))").font(.app(13, weight: .medium))
                    UsageBar(fraction: v.used / v.total).frame(width: 220)
                }
            }
            ActionBar {
                EmptyView()
            } center: {
                if model.removing || model.checkingRemoval { BigButton(title: "", busy: true) {} }
                else if !model.selection.isEmpty {
                    BigButton(title: String(localized: "Move to Trash")) {
                        Task { trashReview = await model.checkRemoval() }
                    }
                    .disabled(model.isLoading)
                }
            } trailing: {
                if !model.selection.isEmpty {
                    Text(verbatim: bytes(model.selectedSize)).font(.app(17, weight: .semibold)).monospacedDigit()
                }
            }
        }
    }
}

struct VolumeCard: View {
    let volume: Volume
    let scan: () -> Void

    var body: some View {
        VStack(spacing: 12) {
            // custom art when provided, otherwise the drive icon macOS uses
            Image(nsImage: Art.image(volume.isStartup ? "volumeInternal" : "volumeExternal") ?? fileIcon(volume.url.path))
                .resizable().scaledToFit().frame(width: 88, height: 88)
            Text(volume.name).font(.app(15, weight: .semibold)).lineLimit(1)
            UsageBar(fraction: volume.used / volume.total)
            Text("\(bytes(volume.free)) free of \(bytes(volume.total))").font(.app(12)).foregroundStyle(.dim)
            Button(String(localized: "Scan"), action: scan).buttonStyle(.pill)
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .glassPanel(radius: 24)
    }
}

/// Fills from empty when it appears; later value changes jump without animation.
struct UsageBar: View {
    let fraction: Double
    @State private var shown = 0.0
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Capsule().fill(.white.opacity(0.15))
            .overlay(alignment: .leading) {
                GeometryReader { g in
                    Capsule()
                        .fill(LinearGradient(colors: [Color(hex: "#FFD54F"), Color(hex: "#FF8A65")], startPoint: .leading, endPoint: .trailing))
                        .frame(width: g.size.width * min(max(shown, 0), 1))
                }
            }
            .frame(height: 6)
            .onAppear { withAnimation(reduceMotion ? nil : .easeOut(duration: 0.9)) { shown = fraction } }
            .accessibilityElement()
            .accessibilityValue(percent(fraction * 100))
            .onChange(of: fraction) { shown = fraction }
    }
}

/// Keep pointer, keyboard and VoiceOver eligibility in sync. A high-level
/// summary is not a trash candidate; a denied measurement isn't proof an
/// entire folder is blocked from removal. The engine's token decides selection.
struct SpaceRowControls {
    let summary: Bool
    let canSelect: Bool
    let canOpen: Bool
    let previewURL: URL?
    let detail: String?
    let completeAndCleanable: Bool
    let lowerBound: Bool

    init(_ entry: SpaceEntry, allowsNavigation: Bool, allowsSelection: Bool) {
        let file = entry.inert ? nil : ReviewRowKey.previewURL(entry.path)
        summary = file == nil
        canSelect = file != nil && entry.selectable && allowsSelection
        canOpen = file != nil && entry.isDir && allowsNavigation
        previewURL = allowsNavigation ? file : nil
        lowerBound = entry.denied || entry.scanStatus == "partial" || entry.scanStatus == "scanning"
        completeAndCleanable = entry.cleanable && !lowerBound
        if entry.denied {
            detail = String(localized: "Partly measured: some folders can't be read")
        } else if entry.scanStatus == "partial" {
            detail = String(localized: "Partly measured")
        } else if entry.scanStatus == "scanning" {
            detail = String(localized: "Measuring…")
        } else if let note = entry.note {
            detail = note
        } else {
            detail = completeAndCleanable ? String(localized: "Safe to clean") : nil
        }
    }

    func spokenValue(selected: Bool) -> String {
        let state: String
        if summary { state = String(localized: "Summary only") }
        else if !canSelect {
            let unavailable = String(localized: "Selection unavailable")
            state = selected ? String(localized: "Selected") + ". " + unavailable : unavailable
        }
        else { state = selected ? String(localized: "Selected") : String(localized: "Not selected") }
        return [detail, state].compactMap { $0 }.joined(separator: ". ")
    }
}

struct EntryRow: View {
    let entry: SpaceEntry
    let selected: Bool
    let hover: Hover
    let allowsNavigation: Bool
    let allowsSelection: Bool
    let toggle: () -> Void
    let open: () -> Void
    @Environment(\.filePreview) private var preview

    var body: some View {
        let path = entry.path
        let controls = SpaceRowControls(entry, allowsNavigation: allowsNavigation, allowsSelection: allowsSelection)
        let openFolder: (() -> Void)? = controls.canOpen ? open : nil
        let select: (() -> Void)? = controls.canSelect ? toggle : nil
        let show: (() -> Void)? = controls.previewURL.flatMap { url in preview.map { panel in { panel.wrappedValue = url } } }
        let primary = openFolder ?? select ?? show
        let size = controls.lowerBound ? String(localized: "At least \(bytes(entry.size))") : bytes(entry.size)
        HStack(spacing: 12) {
            // The row owns the tab stop; the checkmark is still a separate click target.
            if entry.selectable && !controls.summary {
                Button(action: toggle) {
                    Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                        .font(.app(17)).frame(width: 28, height: 28).contentShape(Rectangle())
                }
                .buttonStyle(.plain).focusable(false).disabled(!controls.canSelect)
            } else {
                Color.clear.frame(width: 28, height: 28)
            }
            if entry.rest || entry.symbol != nil {
                Image(systemName: entry.symbol ?? "doc.on.doc").font(.app(20)).frame(width: 34, height: 34)
            } else {
                Image(nsImage: fileIcon(path)).resizable().frame(width: 34, height: 34)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: entry.name).font(.app(14, weight: .medium)).lineLimit(1)
                if let detail = controls.detail {
                    Text(verbatim: detail).font(.app(12)).foregroundStyle(controls.completeAndCleanable ? Color.ok : Color.dim)
                        .lineLimit(2).fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer()
            Text(verbatim: size).font(.app(14)).monospacedDigit()
            Image(systemName: "chevron.right").foregroundStyle(.dim).opacity(controls.canOpen ? 1 : 0)
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 12).fill(.white.opacity(selected || hover.path == path ? 0.12 : 0)))
        // Clicking a folder still opens it. A click on a file only focuses the
        // row: unlike the explicit checkmark or Space it must not mark it for Trash.
        .modifier(ReviewRowFocus(toggle: select, open: openFolder, click: openFolder ?? (primary == nil ? nil : {})))
        .onHover { inside in
            if inside { hover.path = path } else if hover.path == path { hover.path = nil }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: "\(entry.name), \(size)"))
        .accessibilityValue(Text(verbatim: controls.spokenValue(selected: selected)))
        .accessibilityAddTraits(primary == nil ? [] : .isButton)
        .accessibilityHint(controls.canOpen ? String(localized: "Opens this folder.") : "")
        .rowDefaultAction(primary)
        .accessibilityActions {
            if controls.canOpen, let select {
                Button(selected ? String(localized: "Deselect") : String(localized: "Select"), action: select)
            }
            if (controls.canOpen || controls.canSelect), let show {
                Button(String(localized: "Quick Look"), action: show)
            }
        }
        .peekable(controls.previewURL == nil ? "" : path)
        .contextMenu { if controls.previewURL != nil { FileMenu(path: path) } }
    }
}

extension JSON {
    /// A Space Lens entry's name; the overview's rows (never selectable) are the engine's
    /// English area names ("Home", "Applications"…), shown in the user's language.
    var displayName: String {
        let name = self.name.string ?? "?"
        return self.selectable.bool ? name : tr(name)
    }
}

// MARK: bubble map

/// What the map draws: the folders that matter, plus one "Others" bubble for the long tail.
struct BubbleItem: Sendable, Identifiable {
    let id: String
    let name: String
    let size: Double
    let entry: SpaceEntry?

    /// Entries under 1.5% of the total would be specks; they stay in the list, merged here.
    static func from(_ entries: [SpaceEntry]) -> [BubbleItem] {
        let sized = entries.filter { $0.size > 0 }
        let total = sized.map(\.size).reduce(0, +)
        guard total > 0 else { return [] }
        // the "smaller files" row is no bubble of its own: it counts in "Others"
        let big = sized.filter { !$0.inert }.sorted { $0.size > $1.size }.prefix(14).filter { $0.size >= total * 0.015 }
        var items = big.map { e in
            BubbleItem(id: e.path, name: e.name, size: e.size, entry: e)
        }
        let rest = total - big.map(\.size).reduce(0, +)
        if rest >= total * 0.015 {
            items.append(BubbleItem(id: "others", name: String(localized: "Others"), size: rest, entry: nil))
        }
        return items
    }
}

struct BubbleChart: View {
    let items: [BubbleItem]
    let hover: Hover
    let open: (SpaceEntry) -> Void
    @State private var appeared = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// Hover re-renders the chart many times a second; the packing only changes with the folder,
    /// so the unit-radius layout is kept and just scaled.
    @MainActor private static var memo: (sizes: [Double], unit: [Bubble]) = ([], [])

    @MainActor static func layout(_ sizes: [Double], radius: CGFloat) -> [Bubble] {
        let interval = PerformanceTrace.signposter.beginInterval("BubbleChart.layout", id: PerformanceTrace.signposter.makeSignpostID())
        defer { PerformanceTrace.signposter.endInterval("BubbleChart.layout", interval) }
        if memo.sizes != sizes { memo = (sizes, pack(sizes, radius: 1)) }
        return memo.unit.map { Bubble(index: $0.index, center: CGPoint(x: $0.center.x * radius, y: $0.center.y * radius), r: $0.r * radius) }
    }

    private static let tints = ["#5EE6D0", "#4FC3F7", "#7C9CFF", "#B388FF", "#64B5F6"].map(Color.init(hex:))

    var body: some View {
        GeometryReader { g in
            let side = min(g.size.width, g.size.height)
            let bubbles = Self.layout(items.map(\.size), radius: side / 2 * 0.9)
            ZStack {
                Circle()
                    .fill(RadialGradient(colors: [.white.opacity(0.16), .white.opacity(0.03)], center: .topLeading, startRadius: 0, endRadius: side))
                    .glassEffect(.clear, in: .circle)
                    .frame(width: side, height: side)
                    .scaleEffect(appeared ? 1 : 0.92)
                // keyed by the folder, not its slot: a live reorder moves the bubble instead of
                // rebinding it (which replayed its entrance spring)
                ForEach(bubbles.enumerated().map { (rank: $0.offset, b: $0.element, id: items[$0.element.index].id) }, id: \.id) { r in
                    let rank = r.rank, b = r.b
                    BubbleView(item: items[b.index], r: b.r, rank: rank, appeared: appeared || reduceMotion,
                               tint: items[b.index].entry == nil ? Color.white : Self.tints[rank % Self.tints.count],
                               hover: hover, reduceMotion: reduceMotion, open: open)
                        .position(x: g.size.width / 2 + b.center.x, y: g.size.height / 2 + b.center.y)
                }
            }
            .frame(width: g.size.width, height: g.size.height)
        }
        .onAppear { appeared = true }
        // the list next to it says the same, row by row
        .accessibilityHidden(true)
    }
}

/// One bubble; reads the hover itself, so pointing at it redraws it, not the chart.
private struct BubbleView: View {
    let item: BubbleItem
    let r: CGFloat
    let rank: Int
    let appeared: Bool
    let tint: Color
    let hover: Hover
    let reduceMotion: Bool
    let open: (SpaceEntry) -> Void

    var body: some View {
        let isHovered = hover.path == item.id
        Circle()
            .fill(RadialGradient(colors: [tint.opacity(isHovered ? 0.55 : 0.38), tint.opacity(isHovered ? 0.3 : 0.16)],
                                 center: .topLeading, startRadius: 0, endRadius: r * 2))
            .overlay(Circle().strokeBorder(.white.opacity(isHovered ? 0.6 : 0.3), lineWidth: 1))
            .overlay { label }
            .frame(width: r * 2, height: r * 2)
            .contentShape(.circle)
            .scaleEffect(appeared ? (isHovered ? 1.05 : 1) : 0.2)
            .opacity(appeared ? 1 : 0)
            .animation(reduceMotion ? nil : .spring(response: 0.55, dampingFraction: 0.7).delay(Double(rank) * 0.04), value: appeared)
            .animation(reduceMotion ? nil : .spring(response: 0.3, dampingFraction: 0.7), value: isHovered)
            .onHover { inside in
                if inside { hover.path = item.id } else if hover.path == item.id { hover.path = nil }
            }
            .onTapGesture { if let e = item.entry { open(e) } }
            .help(item.name + " · " + bytes(item.size))
    }

    @ViewBuilder private var label: some View {
        let icon = Group {
            if let path = item.entry?.path {
                Image(nsImage: fileIcon(path)).resizable()
            } else {
                Image(systemName: "ellipsis.circle").resizable().foregroundStyle(.white.opacity(0.85))
            }
        }
        if r >= 48 {
            VStack(spacing: 4) {
                icon.frame(width: min(r * 0.42, 64), height: min(r * 0.42, 64))
                Text(verbatim: item.name).font(.app(13, weight: .semibold)).lineLimit(1).minimumScaleFactor(0.7)
                Text(verbatim: bytes(item.size)).font(.app(12)).monospacedDigit().foregroundStyle(.dim)
            }
            .frame(width: r * 1.5)
        } else if r >= 20 {
            icon.frame(width: r * 0.8, height: r * 0.8)
        }
    }
}

struct Bubble {
    let index: Int
    var center: CGPoint
    var r: CGFloat
}

/// Area-proportional circles, largest first, each dropped at the first free spot along an
/// outward spiral, then scaled to fit `radius`.
/// ponytail: greedy spiral, O(n²·steps); fine for the ≤15 bubbles shown, use d3-style front-chain packing if n grows
func pack(_ sizes: [Double], radius: CGFloat) -> [Bubble] {
    let order = sizes.indices.sorted { sizes[$0] > sizes[$1] }
    let maxSize = max(sizes.max() ?? 1, 1)
    var placed: [Bubble] = []
    for i in order {
        let r = max(CGFloat((sizes[i] / maxSize).squareRoot()), 0.06)
        let gap: CGFloat = 0.03
        var angle: CGFloat = 0, p = CGPoint.zero
        while placed.contains(where: { hypot($0.center.x - p.x, $0.center.y - p.y) < $0.r + r + gap }) {
            angle += 0.12
            let d = angle * 0.04
            p = CGPoint(x: cos(angle) * d, y: sin(angle) * d)
        }
        placed.append(Bubble(index: i, center: p, r: r))
    }
    guard !placed.isEmpty else { return [] }
    let minX = placed.map { $0.center.x - $0.r }.min() ?? 0, maxX = placed.map { $0.center.x + $0.r }.max() ?? 0
    let minY = placed.map { $0.center.y - $0.r }.min() ?? 0, maxY = placed.map { $0.center.y + $0.r }.max() ?? 0
    let mid = CGPoint(x: (minX + maxX) / 2, y: (minY + maxY) / 2)
    let extent = placed.map { hypot($0.center.x - mid.x, $0.center.y - mid.y) + $0.r }.max() ?? 1
    let k = radius / extent
    return placed.map { Bubble(index: $0.index, center: CGPoint(x: ($0.center.x - mid.x) * k, y: ($0.center.y - mid.y) * k), r: $0.r * k) }
}
