import Foundation
import Testing
@testable import OpenCleaner

private func event(_ rows: [(String, Int, String)], at: Date = Date(), changed: [String: Any] = [:]) -> JSON {
    // The Rust wire format is whole UNIX seconds (dircache::now), not a fractional Date.
    let measured = Int64(at.timeIntervalSince1970.rounded(.down))
    var e: [String: Any] = ["event": "goal_plan", "plan": 9, "bytes": rows.reduce(0) { $0 + $1.1 },
        "items": rows.count, "measured_at": measured, "cached": false, "cancelled": false,
        "groups": [["id": "developer", "title": "Developer tools", "rules": rows.map { row -> [String: Any] in
            ["id": row.0, "title": row.0, "note": "Redownloaded", "status": "ready", "kept": 0,
             "default": false, "bytes": row.1, "items": 1, "paths": [[row.2, row.1] as [Any]]]
        }]]]
    e.merge(changed, uniquingKeysWith: { _, new in new }); return JSON(e)
}

@Suite("Storage goal")
@MainActor
struct StorageGoalTests {
    @Test func scopeAndSelectionStayIndependent() async throws {
        let goal = StorageGoalModel()
        #expect(goal.preview == nil && !goal.scanning)
        let r = event([("dev.go", 6_000_000_000, "/fixture/Library/Caches/go-build")])
        var requests: [String] = []
        await goal.find { request in
            requests.append(request["op"] as? String ?? "")
            #expect(request["target_bytes"] as? Int64 == 10_000_000_000)
            return AsyncStream { stream in stream.yield(r); stream.finish() }
        }?.value
        #expect(goal.preview?.shortfall == 4_000_000_000)
        let current = JunkModel(); current.selected = ["unrelated"]; current.tickGroup = "trash"
        let review = try #require(goal.review())
        #expect(review.phase == .review && review.selected.isEmpty && review.activeSelection.isEmpty)
        #expect(review.selectedBytes == 0 && review.excluded.isEmpty && review.tickGroup == nil)
        #expect(current.selected == ["unrelated"] && current.tickGroup == "trash")
        #expect(requests == ["goal_scan"]) // opening review sent no scan, clean, remove or permission request
        #expect(goal.review(at: Date().addingTimeInterval(301)) == nil && goal.preview == nil)
    }

    @Test func invalidTargetOrChangedInputCannotUseOldResults() async {
        let goal = StorageGoalModel()
        for input in ["", "0", "-1", "nan", "10.2", "1001", "1000000000000000000000"] {
            goal.targetText = input
            #expect(goal.target == nil)
            #expect(goal.find { _ in Issue.record("invalid inputs must never scan"); return AsyncStream { $0.finish() } } == nil)
        }
        goal.targetText = " 1 "
        #expect(goal.target == 1_000_000_000)
        await goal.find { _ in AsyncStream { s in s.yield(event([])); s.finish() } }?.value
        #expect(goal.preview?.shortfall == 1_000_000_000 && goal.review() == nil)
        goal.targetText = "2"
        #expect(goal.preview == nil && goal.review() == nil)
    }

    @Test func rejectsUnfinishedStaleOrCachedPlans() throws {
        let tick = Date(timeIntervalSince1970: 1_800_000_000)
        let now = tick.addingTimeInterval(0.75)
        let row = [("dev.npm", 20, "/fixture/.npm/_cacache")]
        for patch in [["event": "progress"] as [String: Any], ["event": "plan"], ["cached": true],
                      ["cancelled": true], ["plan": 0], ["bytes": 21], ["groups": []]] {
            #expect(StorageGoalPreview(event(row, at: now, changed: patch), target: 10, now: now) == nil)
        }
        #expect(StorageGoalPreview(event(row, at: now.addingTimeInterval(-301)), target: 10, now: now) == nil)
        #expect(StorageGoalPreview(event(row, at: now.addingTimeInterval(1)), target: 10, now: now) == nil)
        let valid = event(row, at: now)
        #expect(valid.measured_at.double == tick.timeIntervalSince1970)
        let preview = try #require(StorageGoalPreview(valid, target: 10, now: now))
        #expect(preview.shortfall == 0)
        #expect(preview.fresh(at: tick.addingTimeInterval(299.999)))
        #expect(!preview.fresh(at: tick.addingTimeInterval(300)))
    }

    @Test func memoCannotCrossContaminateTwoOpenReviews() throws {
        let now = Date()
        let a = JunkModel(), b = JunkModel()
        let p = try #require(StorageGoalPreview(event([("dev.go", 10, "/fixture/first")], at: now), target: 15, now: now))
        let q = try #require(StorageGoalPreview(event([("dev.go", 20, "/fixture/second")], at: now), target: 15, now: now))
        a.reviewStorageGoal(p); b.reviewStorageGoal(q)
        #expect(a.items(a.rules[0]).first?.path == "/fixture/first")
        #expect(b.items(b.rules[0]).first?.path == "/fixture/second")
    }
}
