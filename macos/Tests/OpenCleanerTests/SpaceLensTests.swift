import Foundation
import Testing
@testable import OpenCleaner

@MainActor
private func finished(_ model: SpaceLensModel) async throws {
    for _ in 0..<300 where model.isLoading { try await Task.sleep(for: .milliseconds(10)) }
    #expect(!model.isLoading && model.error == nil)
}

@MainActor
@Test func spaceLensRevalidatesCachedResultsAfterExternalChanges() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-fresh-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    let model = SpaceLensModel()
    defer {
        model.pause()
        try? fm.removeItem(at: dir)
        try? fm.removeItem(at: ResultCache.url(["space", dir.path]))
    }
    try Data([1]).write(to: dir.appendingPathComponent("old"))
    model.open(dir.path)
    try await finished(model)
    #expect(model.entries.map(\.name) == ["old"])
    model.toggle(try #require(model.entries.first))
    model.pause()
    try fm.removeItem(at: dir.appendingPathComponent("old"))
    try Data([2]).write(to: dir.appendingPathComponent("new"))
    await model.resume()
    // The old result stays visible, but it is explicitly marked as old until remeasured.
    #expect(model.staleDate != nil)
    try await finished(model)
    #expect(model.entries.map(\.name) == ["new"])
    #expect(model.selection.isEmpty)
    #expect(model.staleDate == nil && !model.isLive)
}

@MainActor
@Test func spaceLensStopsOnExitAndOnlyTheLatestScanCanPublish() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-lifecycle-\(UUID().uuidString)")
    let a = dir.appendingPathComponent("a"), b = dir.appendingPathComponent("b")
    for folder in [a, b] { try fm.createDirectory(at: folder, withIntermediateDirectories: true) }
    try Data([1]).write(to: a.appendingPathComponent("first"))
    try Data([2]).write(to: b.appendingPathComponent("last"))
    let model = SpaceLensModel()
    defer {
        model.pause()
        try? fm.removeItem(at: dir)
        for path in [a.path, b.path] { try? fm.removeItem(at: ResultCache.url(["space", path])) }
    }
    await model.resume()
    #expect(!model.isLoading && model.current == nil)
    model.open(a.path)
    await Task.yield()
    model.pause()
    #expect(!model.isLoading)
    await model.resume()
    model.open(b.path)
    try await finished(model)
    #expect(model.entries.map(\.name) == ["last"])
    #expect(model.stack.last! == b.path)
}

@MainActor
@Test func trashProgressLeavesTheUIResponsiveAndKeepsFailures() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-trash-progress-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    for name in ["a", "b"] { try Data([1]).write(to: dir.appendingPathComponent(name)) }
    let model = SpaceLensModel()
    defer {
        model.pause()
        try? fm.removeItem(at: dir)
        try? fm.removeItem(at: ResultCache.url(["space", dir.path]))
    }
    model.open(dir.path)
    try await finished(model)
    for entry in model.entries { model.toggle(entry) }
    let review = try #require(await model.checkRemoval())
    let began = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
    let operation = Task {
        await model.removeSelected(review) { path in
            // A gated fake mover: no real files are trashed, and scheduler speed does not matter.
            began.signal()
            guard !Thread.isMainThread else { return false }
            guard release.wait(timeout: .now() + 5) == .success else { return false }
            return !path.hasSuffix("/b")
        }
    }
    let started = await withCheckedContinuation { reply in
        DispatchQueue.global().async { reply.resume(returning: began.wait(timeout: .now() + 5) == .success) }
    }
    #expect(started)
    #expect(model.removing && model.trashTotal == 2 && model.trashProcessed == 0)
    model.open("/should-not-navigate-during-removal")
    #expect(model.stack.last! == dir.path)
    // Leaving the page stops scanning, but never interrupts a move already in progress.
    model.pause()
    release.signal()
    release.signal()
    await operation.value
    #expect(!model.removing && !model.isLoading)
    #expect(model.trashProcessed == 2 && model.trashed == 1)
    #expect(model.trashError?.contains("b") == true)
}

@Test func spaceSnapshotsParseOnceAndKeepLiveRowsBounded() async {
    let json = JSON(["entries": (0..<200).map { i in
        ["path": "/folder/\(i)", "name": "file\(i)", "size": 200 - i,
         "is_dir": true, "selectable": true, "trash_token": "fixture", "cleanable": i == 0,
         "scan_status": "partial"] as [String: Any]
    }])
    let live = await SpaceSnapshot.prepare(json, live: true)
    let done = await SpaceSnapshot.prepare(json)
    #expect(live.entries.count == 150)
    #expect(done.entries.count == 200)
    let first = done.entries[0]
    #expect(first.path == "/folder/0" && first.name == "file0" && first.size == 200)
    #expect(first.isDir && first.selectable && first.cleanable && first.scanStatus == "partial")
    #expect(done.bubbles.count == 1 && done.bubbles[0].entry == nil)
    #expect(done.bubbles[0].size == 20_100)
    #expect(SpaceSnapshot(JSON(nil), live: false).entries.isEmpty)
}

@MainActor
@Test func spaceLensSkipsLargeDiskPreviewButPublishesEveryFinalRow() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-large-preview-\(UUID().uuidString)")
    let args = ["space", dir.path]
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    let model = SpaceLensModel()
    defer {
        model.pause()
        try? fm.removeItem(at: dir)
        try? fm.removeItem(at: ResultCache.url(args))
    }
    for i in 0..<160 { try Data([1]).write(to: dir.appendingPathComponent("file-\(i)")) }
    let old = ["entries": Array(repeating: ["name": "old", "path": "/old"], count: 151)]
    try ResultCache.save(JSONSerialization.data(withJSONObject: old), for: args)
    model.open(dir.path)
    for _ in 0..<300 where model.isLoading {
        #expect(model.staleDate == nil)
        try await Task.sleep(for: .milliseconds(10))
    }
    #expect(!model.isLoading && model.error == nil)
    #expect(model.entries.count == 160)
    #expect(model.entries.allSatisfy { $0.name.hasPrefix("file-") })
}

@MainActor
@Test func spaceLensCoalescesRapidNavigationButAcceptsTheNextPress() async throws {
    let model = SpaceLensModel()
    defer { model.pause() }
    // Pausing keeps this navigation check independent of filesystem scans.
    model.pause()
    model.stack = ["/first", "/second", "/third"]
    model.back()
    model.back()
    model.startOver()
    #expect(model.stack.count == 2 && model.stack.last! == "/second")
    try await Task.sleep(for: .milliseconds(250))
    model.back()
    #expect(model.stack.count == 1 && model.stack.last! == "/first")
    try await Task.sleep(for: .milliseconds(250))
    model.startOver()
    #expect(model.stack.isEmpty && model.volume == nil)
    let entry = SpaceEntry(JSON(["path": "preserved-on-ignored-press", "selectable": true,
                                 "trash_token": "fixture", "name": "fixture"]))
    model.toggle(entry)
    model.startOver()
    #expect(model.selection == ["preserved-on-ignored-press": "fixture"])
}

@MainActor
@Test func spaceLensCoalescesScanAgainWithoutLockingUntilScanCompletion() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-repeat-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    let model = SpaceLensModel()
    defer {
        model.pause()
        try? fm.removeItem(at: dir)
        try? fm.removeItem(at: ResultCache.url(["space", dir.path]))
    }
    model.open(dir.path)
    try await finished(model)
    model.scanAgain()
    #expect(model.isLoading)
    model.error = "preserved-on-ignored-press"
    model.scanAgain()
    model.back()
    model.startOver()
    #expect(model.error == "preserved-on-ignored-press" && model.stack.count == 1)
    model.error = nil
    try await finished(model)
    try await Task.sleep(for: .milliseconds(250))
    model.scanAgain()
    #expect(model.isLoading)
    try await finished(model)
}

@MainActor
@Test func changingExclusionsClearsSpaceLensPreviewAndSelection() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-exclusion-reset-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: dir) }
    try Data([1]).write(to: dir.appendingPathComponent("item"))
    let model = SpaceLensModel()
    model.open(dir.path)
    try await finished(model)
    model.toggle(try #require(model.entries.first))
    #expect(!model.selection.isEmpty)
    model.pause()
    model.exclusionsChanged()
    #expect(model.entries.isEmpty && model.selection.isEmpty)
}

@MainActor
@Test func spaceLensChecksBeforeOfferingToTrashASelectedItem() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-permission-review-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: dir) }
    let selected = dir.appendingPathComponent("item")
    let original = dir.appendingPathComponent("original")
    try Data([1]).write(to: selected)
    let model = SpaceLensModel()
    model.open(dir.path)
    try await finished(model)
    model.toggle(try #require(model.entries.first))
    let firstReview = try #require(await model.checkRemoval())
    #expect(firstReview.ready.map(\.id) == [selected.path] && firstReview.blocked.isEmpty)
    try fm.moveItem(at: selected, to: original)
    try Data([2]).write(to: selected)
    let blocked = try #require(await model.checkRemoval())
    #expect(!model.isCurrent(firstReview))
    #expect(blocked.ready.isEmpty && blocked.blocked.count == 1)
    #expect(blocked.blocked[0].reason?.contains("changed") == true && blocked.blocked[0].permission == nil)
    await model.removeSelected(blocked) { _ in Issue.record("All-blocked reviews must not dispatch a move"); return false }
    #expect(model.trashTotal == 0)
    #expect(fm.fileExists(atPath: selected.path) && fm.fileExists(atPath: original.path))
}

@Test func permissionHintsOnlyRouteRecognizedScopes() {
    let none = JSON(nil)
    let hints = JSON([
        ["area": "app_management"],
        ["area": "unknown"],
        ["area": "files_and_folders"],
        ["area": "app_management"]
    ])
    #expect(MacPermissionArea.list(none).isEmpty)
    #expect(MacPermissionArea.list(hints) == [.filesAndFolders, .appManagement])
    #expect(MacPermissionArea(JSON(["area": "full_disk_access"]))?.pane == "Privacy_AllFiles")
}

@MainActor
@Test func spaceLensMixedReviewMovesOnlyTheExplicitlyReadySubset() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-mixed-review-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    let ready = dir.appendingPathComponent("ready"), blocked = dir.appendingPathComponent("blocked")
    try Data(repeating: 3, count: 8200).write(to: ready)
    try Data([7]).write(to: blocked)
    let model = SpaceLensModel()
    defer { model.pause(); try? fm.removeItem(at: dir) }
    model.open(dir.path)
    try await finished(model)
    for entry in model.entries { model.toggle(entry) }
    let scannedReady = try #require(model.entries.first { $0.path == ready.path }?.measuredBytes)
    let scannedBlocked = try #require(model.entries.first { $0.path == blocked.path }?.measuredBytes)
    try fm.moveItem(at: blocked, to: dir.appendingPathComponent("parked"))
    try Data([8]).write(to: blocked)
    let review = try #require(await model.checkRemoval())
    #expect(review.ready.map(\.id) == [ready.path] && review.readyBytes == scannedReady)
    #expect(review.blocked.map(\.id) == [blocked.path] && review.blockedBytes == scannedBlocked)
    #expect(review.blocked[0].reason?.contains("changed") == true && review.blocked[0].permission == nil)
    #expect(model.trashed == 0 && model.trashTotal == 0)
    await model.removeSelected(review) { path in
        #expect(path == ready.path)
        return true // No actual Trash or ledger write.
    }
    #expect(model.trashed == 1 && model.trashTotal == 1)
    #expect(fm.fileExists(atPath: ready.path) && fm.fileExists(atPath: blocked.path))
}

@MainActor
@Test func spaceLensOldConsentsDoNotSurviveASelectionOrExclusionChange() async throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("oc-stale-review-\(UUID().uuidString)")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    for name in ["one", "two"] { try Data([1]).write(to: dir.appendingPathComponent(name)) }
    let model = SpaceLensModel()
    defer { model.pause(); try? fm.removeItem(at: dir) }
    model.open(dir.path)
    try await finished(model)
    let first = try #require(model.entries.first), last = try #require(model.entries.last)
    model.toggle(first)
    let before = try #require(await model.checkRemoval())
    model.toggle(last)
    let refuseMove: @Sendable (String) -> Bool = { _ in Issue.record("Stale review dispatched a move"); return false }
    await model.removeSelected(before, moveToTrash: refuseMove)
    #expect(model.trashTotal == 0 && model.trashError != nil)
    model.toggle(last) // Returning to the old selection must still require a new review.
    #expect(!model.isCurrent(before))
    let after = try #require(await model.checkRemoval())
    model.exclusionsChanged()
    await model.removeSelected(after, moveToTrash: refuseMove)
    #expect(model.trashTotal == 0 && model.selection.isEmpty)
}

@Test func spaceTrashReviewsRequireAnExplicitResultForEveryOriginalToken() throws {
    func entry(_ name: String, _ bytes: UInt64) -> SpaceEntry {
        SpaceEntry(JSON(["path": "/\(name)", "name": name, "selectable": true, "trash_token": name,
                         "size": NSNumber(value: bytes)] as [String: Any]))
    }
    let big: UInt64 = 9_007_199_254_740_993 // remains exact even past Double's integer precision
    let entries = [entry("one", big), entry("two", 12)]
    let first: [String: Any] = ["path": "/one", "trash_token": "one", "ready": true]
    let second: [String: Any] = ["path": "/two", "trash_token": "two", "ready": false, "reason": "fixture",
                                 "permission_area": "files_and_folders"]
    func parse(_ items: [[String: Any]]) throws -> SpaceTrashReview? {
        let data = try JSONSerialization.data(withJSONObject: ["ok": true, "items": items] as [String: Any])
        return SpaceTrashReview(reply: JSON(data: data), generation: UUID(), selection: ["/one": "one", "/two": "two"], entries: entries)
    }
    let valid = try #require(try parse([first, second]))
    #expect(valid.readyBytes == big && valid.blockedBytes == 12)
    #expect(valid.ready[0].permission == nil && valid.blocked[0].permission == .filesAndFolders)
    #expect(try parse([]) == nil)
    #expect(try parse([first]) == nil)
    #expect(try parse([first, first]) == nil)
    for override in [["path": "/other"], ["trash_token": "replaced"], ["ready": "true"], ["reason": ""]] {
        #expect(try parse([first, second.merging(override) { $1 }]) == nil)
    }
    #expect(try parse([first.merging(["reason": "contradiction"]) { $1 }, second]) == nil)
    #expect(try parse([first, second.merging(["permission_area": "unknown"]) { $1 }])?.blocked[0].permission == nil)
}
