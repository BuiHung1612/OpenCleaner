import AppKit
import Foundation
import SwiftUI
import Testing
@testable import OpenCleaner

private let browser = JSON(["name": "Example Browser", "processes": 2])
private let worker = JSON(["name": "fixture", "pid": 412])
private let row = JSON(["name": "fixture", "pid": 412, "started": 1234, "can_quit": true, "cpu": 92.0, "memory_bytes": 100])

private func report(_ rows: [JSON], cpu: Double, memory: Double, pressure: String? = nil) -> JSON {
    var scope: [String: Any] = ["count": rows.count, "cpu": cpu, "memory_bytes": memory]
    scope["pressure"] = pressure
    return JSON(["ok": true, "findings": rows.compactMap(\.raw), "scope": scope])
}

@Test func processReviewPreservesRowScopeAndIdentity() throws {
    let group = try #require(ProcessReviewTarget(row: browser, metric: .memory, grouped: true))
    let single = try #require(ProcessReviewTarget(row: worker, metric: .cpu, grouped: false))
    #expect(group.request["app"] as? String == "Example Browser")
    #expect(group.request["pid"] == nil)
    #expect(single.request["pid"] as? Int32 == 412)
    #expect(ProcessReviewTarget(row: worker, metric: .cpu, grouped: true)?.pid == nil)
    #expect(ProcessReviewTarget(row: browser, metric: .cpu, grouped: false) == nil)
    #expect(ProcessReviewTarget(row: JSON(["name": "fixture", "pid": 1]), metric: .cpu, grouped: false) == nil)
}

@MainActor
@Test func processReviewMeasuresActualBeforeAndAfterOnlyWhenQuitConfirmed() async throws {
    let target = try #require(ProcessReviewTarget(row: browser, metric: .memory, grouped: true))
    let process = try #require(ReviewedProcess(row))
    var ops: [String] = []
    var quit = false
    let model = ProcessReviewModel(target: target, ask: { req in
        let op = req["op"] as! String
        ops.append(op)
        switch op {
        case "hogs": return quit ? report([], cpu: 0, memory: 0, pressure: "normal")
                               : report([row], cpu: 92, memory: 100, pressure: "warning")
        default:
            #expect(req["pid"] as? Int32 == 412)
            #expect(req["started"] as? Int64 == 1234)
            #expect(req["force"] as? Bool == false)
            quit = true
            return JSON(["ok": true, "outcome": "exited"])
        }
    }, settle: {})
    #expect(await model.perform(.process(process, force: false)))
    #expect(ops == ["hogs", "quit_process", "hogs"])
    #expect(model.before?.memory == 100)
    #expect(model.before?.pressure == "warning")
    #expect(model.after?.pressure == "normal")
    #expect(model.after?.count == 0)
}

@MainActor
@Test func processReviewWillNotQuitReusedPIDOrOfferForceUntilTimeout() async throws {
    let target = try #require(ProcessReviewTarget(row: worker, metric: .cpu, grouped: false))
    let process = try #require(ReviewedProcess(row))
    var started = 1235
    var quitOps = 0
    let model = ProcessReviewModel(target: target, ask: { req in
        if req["op"] as? String == "hogs" {
            return report([JSON(["name": "fixture", "pid": 412, "started": started, "can_quit": true])], cpu: 12, memory: 1)
        }
        quitOps += 1
        return JSON(["ok": true, "outcome": "still_running"])
    }, settle: {})
    #expect(await !model.perform(.process(process, force: true)))
    #expect(await !model.perform(.process(process, force: false)))
    #expect(quitOps == 0)
    #expect(model.error != nil)
    started = 1234
    #expect(await !model.perform(.process(process, force: false)))
    #expect(quitOps == 1)
    #expect(model.forceCandidate?.id == process.id)
    #expect(model.after == nil)
    #expect(await !model.perform(.process(process, force: true)))
    #expect(quitOps == 2)
    #expect(model.forceCandidate == nil)
}

@MainActor
@Test func processReviewDoesNotMistakeMeasurementFailureForZero() async throws {
    let target = try #require(ProcessReviewTarget(row: worker, metric: .cpu, grouped: false))
    let process = try #require(ReviewedProcess(row))
    var quit = false
    let model = ProcessReviewModel(target: target, ask: { req in
        if req["op"] as? String == "hogs" {
            return quit ? JSON(["ok": false, "error": "fixture read failure"]) : report([row], cpu: 92, memory: 100)
        }
        quit = true
        return JSON(["ok": true, "outcome": "exited"])
    }, settle: {})
    #expect(await model.perform(.process(process, force: false)))
    #expect(model.before?.cpu == 92)
    #expect(model.after == nil)
    #expect(model.error == "fixture read failure")
}

@MainActor
@Test func processReviewQuitsOnlyItsOwnDisposableFixtureThroughRealEngine() async throws {
    let fixture = Process()
    fixture.executableURL = URL(fileURLWithPath: "/bin/sleep")
    fixture.arguments = ["15"]
    try fixture.run()
    defer { if fixture.isRunning { fixture.terminate() } }
    let dashboardRow = JSON(["name": "sleep", "pid": fixture.processIdentifier])
    let target = try #require(ProcessReviewTarget(row: dashboardRow, metric: .cpu, grouped: false))
    let model = ProcessReviewModel(target: target, settle: {})
    await model.refresh()
    let process = try #require(model.rows.first)
    #expect(model.rows.count == 1)
    #expect(process.id.pid == fixture.processIdentifier)
    #expect(await model.perform(.process(process, force: false)))
    #expect(model.before?.count == 1)
    #expect(model.after?.count == 0)
}

@MainActor
@Test func processReviewTitleIsVisibleInTheDashboardSheet() throws {
    let target = try #require(ProcessReviewTarget(row: browser, metric: .memory, grouped: true))
    // The sheet has its own Dashboard-colored surface, even over a light system background.
    let content = ProcessReviewSheet(target: target, didQuit: {})
        .frame(width: 620, height: 475)
        .background(.white)
        .foregroundStyle(.white)
        .tint(.white)
        .environment(\.colorScheme, .light)
    let renderer = ImageRenderer(content: content)
    let image = NSBitmapImageRep(cgImage: try #require(renderer.cgImage))
    // The heading and the target name occupy the left side of the header, away from controls.
    let surface = try #require(image.colorAt(x: 8, y: 8)?.usingColorSpace(.deviceRGB))
    #expect(surface.blueComponent > surface.redComponent && surface.blueComponent < 0.65)
    var brightPixels = 0
    for y in 20..<90 {
        for x in 20..<260 {
            if let color = image.colorAt(x: x, y: y)?.usingColorSpace(.deviceRGB),
               min(color.redComponent, color.greenComponent, color.blueComponent) > 0.78 {
                brightPixels += 1
            }
        }
    }
    #expect(brightPixels > 80, "Process Doctor heading and app name must be legible on the sheet")
}
