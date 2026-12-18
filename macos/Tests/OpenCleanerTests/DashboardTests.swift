import Foundation
import Testing
@testable import OpenCleaner

private func tips(_ status: [String: Any]) -> [DashboardPage.Suggestion] {
    DashboardPage.suggestions(status: JSON(status), junkBytes: nil, devtoolsBytes: 0)
}

@Test func memoryPressureTipNamesTheBiggestAppAndOpensMemory() throws {
    let status: [String: Any] = [
        "memory": ["pressure": "warning", "swap_used": 1, "swap_total": 10],
        "top_apps": [["name": "Small", "memory_bytes": 1e9], ["name": "Chrome", "memory_bytes": 4e9]],
    ]
    let tip = try #require(tips(status).first)
    #expect(tip.detail == .memory && tip.text.contains("Chrome"))
}

@Test func highSwapAloneTriggersTheMemoryTipAndNormalDoesNot() {
    #expect(tips(["memory": ["pressure": "normal", "swap_used": 9, "swap_total": 10]]).first?.detail == .memory)
    #expect(tips(["memory": ["pressure": "normal", "swap_used": 1, "swap_total": 10]]).isEmpty)
    // no top app known: still advises, without a name
    #expect(tips(["memory": ["pressure": "critical"]]).count == 1)
}

@Test func fullDiskWithSnapshotsAddsPurgeableAdviceAndTipsCapAtFour() {
    let disk: [String: Any] = ["mount": "/", "total": 100e9, "used": 95e9, "purgeable": 10e9, "snapshots": 2]
    let status: [String: Any] = ["disks": [disk], "memory": ["pressure": "critical"], "trash_size": 5e9]
    let out = DashboardPage.suggestions(status: JSON(status), junkBytes: 9e9, devtoolsBytes: 9e9)
    #expect(out.count == 4)
    #expect(out.contains { $0.detail == .disk })
    // a roomy disk gets neither
    #expect(tips(["disks": [["mount": "/", "total": 100e9, "used": 40e9, "snapshots": 3]]]).isEmpty)
}

@Test func healthReportsTheWorstProblem() {
    let ok = DashboardPage.health(status: JSON(["memory": ["pressure": "normal", "swap_total": 0, "swap_used": 0],
                                                "disks": [["mount": "/", "total": 100, "used": 30]]] as [String: Any]), thermal: .nominal)
    #expect(ok.level == .good && ok.target == nil)
    let warn = DashboardPage.health(status: JSON(["memory": ["pressure": "warning"]]), thermal: .nominal)
    #expect(warn.level == .attention && warn.target == .memory)
    let hot = DashboardPage.health(status: JSON(["memory": ["pressure": "warning"]]), thermal: .critical)
    #expect(hot.level == .critical && hot.target == .cpu)
    let disk = DashboardPage.health(status: JSON(["disks": [["mount": "/", "total": 100, "used": 97]]]), thermal: .fair)
    #expect(disk.level == .critical && disk.target == .disk)
}

@Test func historyKeepsTheLast60AndSkipsMissingFields() {
    var h = StatusHistory()
    for i in 0..<70 { h.append(JSON(["cpu": ["usage": Double(i)], "disks": [["mount": "/", "read_bps": 5]]])) }
    #expect(h[.cpu].count == 60 && h[.cpu].first == 10 && h[.cpu].last == 69)
    #expect(h[.read].count == 60)
    #expect(h[.gpu].isEmpty && h[.down].isEmpty && h[.memory].isEmpty)
}

@Test func coreLabelsAndSwapWords() {
    let cores = [["kind": "performance"], ["kind": "efficiency"], ["kind": "performance"], [:]].map { JSON($0) }
    #expect(DashboardPage.coreLabels(cores).prefix(3) == ["P1", "E1", "P2"])
    #expect(DashboardPage.coreLabels(cores)[3].contains("4"))
    #expect(DashboardPage.swapActivity(JSON(["swapouts_per_s": 80])) == "Swapping heavily")
    #expect(DashboardPage.swapActivity(JSON(["swapouts_per_s": 0, "swapins_per_s": 0])) == "Not swapping")
    #expect(DashboardPage.swapActivity(JSON([:])) == nil)
}

@Test func dashboardHealthLabelsUnknownAndOldReadingsInsteadOfGood() {
    let now = Date()
    let healthy = JSON(["memory": ["pressure": "normal", "swap_total": 10, "swap_used": 1],
                        "disks": [["mount": "/", "total": 100, "used": 50]]] as [String: Any])
    func display(_ updated: Date?, _ loading: Bool = false, _ failed: Bool = false) -> DashboardPage.Health.Level {
        DashboardPage.displayHealth(status: healthy, thermal: .nominal, updatedAt: updated,
                                    loading: loading, failed: failed, now: now).level
    }
    #expect(display(nil) == .loading)
    #expect(display(nil, true) == .loading)
    #expect(display(nil, false, true) == .unavailable)
    #expect(display(now, true) == .stale)
    #expect(display(now, false, true) == .stale)
    #expect(display(now - DashboardPage.healthFreshFor) == .stale)
    #expect(display(now) == .good)
    #expect(DashboardPage.health(status: JSON(nil), thermal: .nominal).level == .incomplete)
    #expect(DashboardPage.health(status: JSON(["memory": ["pressure": "normal"]]), thermal: .nominal).level == .incomplete)
    let missingSwap = JSON(["memory": ["pressure": "normal"], "disks": [["total": 100, "used": 40]]] as [String: Any])
    #expect(DashboardPage.health(status: missingSwap, thermal: .fair).level == .incomplete)
}
