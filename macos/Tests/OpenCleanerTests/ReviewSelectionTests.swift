import Foundation
import Testing
@testable import OpenCleaner

/// Pure review fixtures: paths are labels only. Even tests of the dispatch boundary inject
/// an in-memory event stream; nothing here scans a machine or touches a file/the Trash.
@Suite("Review scope and confirmation")
@MainActor
struct ReviewSelectionTests {
    private let a = "/fixture/match-alpha", b = "/fixture/beta", c = "/fixture/gamma"

    private func rule(_ id: String, _ paths: [String], on: Bool = false, status: String = "ready") -> [String: Any] {
        ["id": id, "title": id, "status": status, "default": on, "items": paths.count,
         "bytes": 10 * paths.count, "paths": paths.map { [$0, 10] as [Any] }]
    }

    private func plan(_ id: Int = 1, broken: Bool = false) -> JSON {
        var caches = rule("Caches", [a, b])
        if broken { caches["items"] = 3 }
        let first: [String: Any] = ["id": "dev", "rules": [caches, rule("Held", ["/fixture/locked"], on: true, status: "in_use")]]
        let second: [String: Any] = ["id": "sys", "rules": [rule("Logs", [c], on: true)]]
        return JSON(["plan": id, "event": "plan", "groups": [first, second]])
    }

    private func list(_ id: Int = 10) -> JSON {
        let paths = [a, b, c]
        return JSON(["event": "picks", "plan": id, "items": paths.enumerated().map { i, path -> [String: Any] in
            ["path": path, "name": (path as NSString).lastPathComponent, "group": i == 2 ? "B" : "A",
             "bytes": 10, "preselect": i == 2]
        }])
    }

    private func children(_ root: String) -> [JSON] {
        [JSON(["path": root + "/one", "size": 4]), JSON(["path": root + "/two", "size": 6])]
    }

    @Test func junkBulkChangesOnlyVisiblePathsAndNeverWidensTheGroup() throws {
        let model = JunkModel()
        model.finishScan(plan())
        model.onlyGroup = "dev"
        model.filter.query = "match-alpha"
        let filtered = model.choices()
        #expect(filtered.visible == 1 && filtered.risky == 1 && filtered.outsideGroup == 1)
        #expect(!model.selected.contains("Held"))
        model.setShown(filtered, on: true)
        let approved = try #require(model.approval())
        #expect(approved.rules == ["Caches"] && approved.skip == [b] && approved.count == 1 && approved.bytes == 10)

        model.filter.query = "beta"
        #expect(model.choices().hidden == 1 && model.approval() == nil)
        model.setShown(filtered, on: false) // bulk control from an old view cannot change the new scope
        model.setShown(model.choices(), on: false) // Deselect what is visible, not the retained alpha
        #expect(model.choices().hidden == 1)
        model.showSelected()
        #expect(model.onlyGroup == "dev" && model.expanded.contains("Caches"))
        #expect(model.approval() == approved) // Logs was never brought into the deletion

        model.filter.query = "Caches" // rule title intentionally shows both of its items
        model.setShown(model.choices(), on: true)
        #expect(model.approval()?.count == 2)
        model.filter.query = "beta"
        model.deselectHidden()
        let visibleOnly = try #require(model.approval())
        #expect(visibleOnly.targets == [b] && visibleOnly.skip == [a])
        #expect(model.choices().outsideGroup == 1) // outside the explicit group remains untouched
    }

    @Test func junkKeepsPartialChildrenAndDispatchesOnlyTheFrozenRequest() async throws {
        let model = JunkModel()
        model.finishScan(plan())
        model.onlyGroup = "dev"
        let caches = try #require(model.rules.first { $0.id.string == "Caches" })
        model.parts.children[a] = children(a)
        model.toggleChild(a + "/one", of: a, in: caches)
        model.setShown(model.choices(), on: true) // also select beta; must not restore alpha/two
        let approved = try #require(model.approval())
        #expect(approved.parts == [a: [a + "/one"]] && approved.bytes == 14)
        #expect(Set(approved.targets) == [a + "/one", b])
        var sent: JSON?
        let dispatch = try #require(model.clean(approved) { request in
            sent = JSON(request)
            return AsyncStream { $0.yield(JSON(["event": "cleaned"])); $0.finish() }
        })
        model.selected = ["Logs"]; model.excluded = [a]; model.parts = Parts()
        await dispatch.value
        #expect(sent?.op.string == "clean" && sent?.rules.strings == ["Caches"])
        #expect(sent?.parts[a].strings == [a + "/one"])
    }

    @Test func collapsedPartialTargetsAreListedAndCountedIndividually() throws {
        let model = JunkModel()
        model.finishScan(plan()); model.onlyGroup = "dev"
        let rule = try #require(model.rules.first { $0.id.string == "Caches" })
        model.parts.children[a] = [JSON(["path": a + "/one", "size": 4]), JSON(["path": a + "/two", "size": 3]),
                                   JSON(["path": a + "/three", "size": 3])]
        model.toggleChild(a + "/one", of: a, in: rule)
        model.toggleChild(a + "/two", of: a, in: rule)
        #expect(model.expanded.isEmpty && model.parts.open.isEmpty)
        let approval = try #require(model.approval())
        #expect(model.choices().checked == 1 && approval.count == 2 && approval.bytes == 7)
        #expect(approval.targets == [a + "/one", a + "/two"])
        #expect(approval.skip == [b])
    }

    @Test func junkRejectsAChangedPlanFilterAndIncompleteRule() throws {
        let model = JunkModel()
        model.finishScan(plan())
        let old = try #require(model.approval())
        model.filter.query = "match-alpha"
        let reject: ([String: Any]) -> AsyncStream<JSON> = { _ in
            Issue.record("A stale approval must never dispatch"); return AsyncStream { $0.finish() }
        }
        #expect(model.clean(old, using: reject) == nil && model.phase == .review)
        model.filter.query = ""
        model.finishScan(plan(2))
        #expect(model.clean(old, using: reject) == nil)
        model.finishScan(plan(3, broken: true))
        model.selected.insert("Caches")
        #expect(model.approval() == nil)
    }

    @Test func picksDiscloseSelectionsHiddenBySearchOrCategoryAndRetainParts() async throws {
        let model = PicksModel()
        model.finishFind(list())
        model.only = "A"; model.filter.query = "match-alpha"
        #expect(model.hiddenCount == 1 && model.approval() == nil)
        model.parts.children[a] = children(a)
        model.toggle(child: a + "/one", of: 0)
        model.setShown(model.shown.flatMap(\.indexes), on: true, forPlan: 10)
        #expect(model.selected == [0, 2] && model.parts.leaves(a) == [a + "/one"])
        model.filter.query = "beta"
        #expect(model.hiddenCount == 2)
        model.setShown([0], on: false, forPlan: 10) // now a stale filter
        model.showSelected()
        #expect(model.filter.query.isEmpty && model.only == nil && model.parts.open.contains(a))
        let approved = try #require(model.approval())
        #expect(approved.indexes == [0, 2] && approved.bytes == 14)
        #expect(approved.targets == [a + "/one", c])
        var sent: JSON?
        let dispatch = try #require(model.act(approved) { request in
            sent = JSON(request); return AsyncStream { $0.yield(JSON(["event": "removed"])); $0.finish() }
        })
        model.selected = [1]; model.parts = Parts()
        await dispatch.value
        #expect(sent?.op.string == "remove" && sent?.items.array.compactMap(\.double) == [0, 2])
        #expect(sent?.parts["0"].strings == [a + "/one"])
    }

    @Test func picksRejectStaleApprovalAndIndexesFromAnotherPlan() throws {
        let model = PicksModel()
        model.finishFind(list())
        let old = try #require(model.approval())
        model.finishFind(list(11))
        model.setShown([0, 1, 2], on: true, forPlan: 10)
        #expect(model.selected == [2])
        let reject: ([String: Any]) -> AsyncStream<JSON> = { _ in
            Issue.record("Another list must never reuse an old approval"); return AsyncStream { $0.finish() }
        }
        #expect(model.act(old, using: reject) == nil)
        let current = try #require(model.approval())
        model.only = "A"
        #expect(model.act(current, using: reject) == nil)
        model.deselectHidden()
        #expect(model.selected.isEmpty)
        model.selected = [2]
        model.showSelected()
        model.toggle(1)
        #expect(model.act(current, using: reject) == nil)
    }

    @Test func uninstallerDoesNotLoseTrackOfHiddenOrNoLongerInstalledApps() {
        let model = AppsModel()
        let alpha = ["name": "Alpha", "path": a] as [String: Any]
        let beta = ["name": "Beta", "path": b] as [String: Any]
        model.receive(JSON(["event": "apps", "apps": [alpha, beta]]))
        model.chosen = [a, b]; model.query = "Alpha"
        #expect(model.hiddenChosen == 1)
        model.query = ""
        #expect(model.hiddenChosen == 0 && model.chosen.count == 2)
        model.receive(JSON(["event": "apps", "apps": [alpha]]))
        #expect(model.chosen == [a])
    }
}
