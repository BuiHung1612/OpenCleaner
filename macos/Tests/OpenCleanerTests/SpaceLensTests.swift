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
    model.selection = [dir.appendingPathComponent("old").path]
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
    model.selection = Set(model.entries.map(\.path))
    let began = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
    let operation = Task {
        await model.removeSelected { path in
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
         "is_dir": true, "selectable": true, "cleanable": i == 0,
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
    model.selection = ["preserved-on-ignored-press"]
    model.startOver()
    #expect(model.selection == ["preserved-on-ignored-press"])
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
