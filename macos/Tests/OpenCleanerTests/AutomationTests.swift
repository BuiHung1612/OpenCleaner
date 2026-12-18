import Foundation
import Testing
@testable import OpenCleaner

@Test func unattendedCleanTakesOnlyDefaultReadyRulesAndNeverTheTrash() {
    let plan = JSON([
        "plan": 7,
        "groups": [
            ["id": "caches", "rules": [
                ["id": "user_caches", "group": "caches", "default": true, "status": "ready", "bytes": 100],
                ["id": "off_by_default", "group": "caches", "default": false, "status": "ready", "bytes": 50],
                ["id": "app_running", "group": "caches", "default": true, "status": "in_use", "bytes": 10],
                ["id": "nothing", "group": "caches", "default": true, "status": "empty", "bytes": 0],
            ]],
            ["id": "trash", "rules": [
                ["id": "trash", "group": "trash", "default": true, "status": "ready", "bytes": 999],
                ["id": "other_trash", "group": "trash", "default": true, "status": "ready", "bytes": 999],
            ]],
        ],
    ] as [String: Any])
    #expect(AutoClean.safeRules(plan).compactMap(\.id.string) == ["user_caches"])
    #expect(AutoClean.safeRules(JSON(nil)).isEmpty)
}

@Test func scheduleIsDueAfterAWeekOrAMonth() {
    var cal = Calendar(identifier: .gregorian)
    cal.timeZone = TimeZone(identifier: "UTC")!
    let jan1 = cal.date(from: DateComponents(year: 2026, month: 1, day: 1))!
    let day = 86400.0
    #expect(AutoClean.isDue(last: nil, now: jan1, monthly: false, calendar: cal))
    #expect(!AutoClean.isDue(last: jan1, now: jan1 + 6 * day, monthly: false, calendar: cal))
    #expect(AutoClean.isDue(last: jan1, now: jan1 + 7 * day, monthly: false, calendar: cal))
    #expect(!AutoClean.isDue(last: jan1, now: jan1 + 30 * day, monthly: true, calendar: cal))
    #expect(AutoClean.isDue(last: jan1, now: jan1 + 31 * day, monthly: true, calendar: cal))
}

@Test func lowDiskAlertsOnceUntilSpaceRecovers() {
    let t = 10e9
    #expect(AutoClean.lowDisk(free: 9e9, threshold: t, notified: false) == (true, true))
    #expect(AutoClean.lowDisk(free: 8e9, threshold: t, notified: true) == (false, true))
    #expect(AutoClean.lowDisk(free: 11e9, threshold: t, notified: true) == (false, true))
    #expect(AutoClean.lowDisk(free: 12.5e9, threshold: t, notified: true) == (false, false))
    #expect(AutoClean.lowDisk(free: 9e9, threshold: t, notified: false) == (true, true))
}

/// No engine, notifications, disk scan or cleanup is started by these fixtures.
private func jobEvents(_ rows: [JSON]) -> AsyncStream<JSON> {
    AsyncStream { continuation in
        for row in rows { continuation.yield(row) }
        continuation.finish()
    }
}

@Test func menuScanRequiresACompleteSafePlan() async throws {
    let empty = JSON(["event": "plan", "plan": 17, "groups": [], "cancelled": false] as [String: Any])
    #expect(try await AutoClean.selection(from: jobEvents([empty])) == nil)
    let rule: [String: Any] = ["id": "cache1", "group": "caches", "default": true, "status": "ready", "bytes": 41]
    let plan = JSON(["event": "plan", "plan": 17, "groups": [["id": "caches", "rules": [rule]]], "cancelled": false] as [String: Any])
    #expect(try await AutoClean.selection(from: jobEvents([plan])) == AutoClean.Selection(plan: 17, rules: ["cache1"], bytes: 41))
    // A partial measurement, a missing final plan, an engine error or malformed data isn't "Nothing to clean".
    for rows in [[], [JSON(["event": "progress", "bytes": 41] as [String: Any])],
                 [JSON(["event": "error", "error": "unreadable"])],
                 [JSON(["event": "plan", "plan": 1, "cancelled": false] as [String: Any])],
                 [JSON(["event": "plan", "plan": 1, "cancelled": false, "groups": [["id": "caches"]]] as [String: Any])],
                 [empty, JSON(["event": "error", "error": "engine failed"])]] {
        await #expect(throws: AutoClean.JobError.self) { try await AutoClean.selection(from: jobEvents(rows)) }
    }
    let aborted = JSON(["event": "plan", "plan": 17, "groups": [], "cancelled": true] as [String: Any])
    await #expect(throws: CancellationError.self) { try await AutoClean.selection(from: jobEvents([aborted])) }
}

@Test func menuCleanSeparatesMeasuredSuccessPartialAndMissingCompletion() async throws {
    func cleaned(removed: Int, bytes: Int, skipped: Int = 0, failed: Int = 0, cancelled: Bool = false) -> JSON {
        JSON(["event": "cleaned", "removed": removed, "bytes": bytes, "skipped": skipped, "failed": failed, "cancelled": cancelled] as [String: Any])
    }
    let ok = try await AutoClean.summary(from: jobEvents([cleaned(removed: 1, bytes: 7)]))
    #expect(ok.complete && ok.freedBytes == 7 && ok.removed == 1)
    let partial = try await AutoClean.summary(from: jobEvents([cleaned(removed: 1, bytes: 7, skipped: 2, failed: 3)]))
    #expect(!partial.complete && partial.skipped == 2 && partial.failed == 3 && partial.freedBytes == 7)
    let stopped = try await AutoClean.summary(from: jobEvents([cleaned(removed: 0, bytes: 0, cancelled: true)]))
    #expect(!stopped.complete && stopped.cancelled)
    let zero = try await AutoClean.summary(from: jobEvents([cleaned(removed: 0, bytes: 0)]))
    #expect(zero.complete && zero.title == String(localized: "Nothing was removed"))
    for rows in [[], [JSON(["event": "progress", "bytes": 88] as [String: Any])],
                 [JSON(["event": "error", "error": "failed"])], [JSON(["event": "cleaned", "error": "plan expired"])],
                 [JSON(["event": "cleaned", "bytes": 0] as [String: Any])]] {
        await #expect(throws: AutoClean.JobError.self) { try await AutoClean.summary(from: jobEvents(rows)) }
    }
}
