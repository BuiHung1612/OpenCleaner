import Foundation
import Testing
@testable import OpenCleaner

@Test func resultCacheRoundTrip() throws {
    let args = ["test-\(UUID().uuidString)"]
    defer { try? FileManager.default.removeItem(at: ResultCache.url(args)) }
    #expect(ResultCache.load(args) == nil)
    try ResultCache.save(Data(#"{"entries":[{"name":"x"}]}"#.utf8), for: args)
    let hit = try #require(ResultCache.load(args))
    #expect(hit.json.entries.array.first?.name.string == "x")
    #expect(abs(hit.date.timeIntervalSinceNow) < 60)
    #expect(ResultCache.url(args) != ResultCache.url(args + ["/tmp"]))
}

@Test func resultCacheWritesOriginalEngineBytes() async throws {
    let args = ["test-raw-\(UUID().uuidString)"]
    defer { try? FileManager.default.removeItem(at: ResultCache.url(args)) }
    let data = Data(#"{ "event": "space", "entries": [], "total_size": 1234567890123456789 }"#.utf8)
    await ResultCache.write(JSON(data: data), for: args)
    #expect(try Data(contentsOf: ResultCache.url(args)) == data)
    #expect(ResultCache.load(args)?.json.event.string == "space")
    await ResultCache.write(JSON(["entries": [["name": "constructed"]]]), for: args)
    #expect(ResultCache.load(args)?.json.entries.array.first?.name.string == "constructed")
}

@MainActor
@Test func appsShownTracksAppsSizesAndQuery() {
    let model = AppsModel()
    model.receive(JSON(["event": "apps", "apps": [
        ["name": "Alpha", "path": "/Alpha.app"], ["name": "Beta", "path": "/Beta.app"]
    ]]))
    model.receive(JSON(["event": "sizes", "sizes": [10, 30]]))
    #expect(model.shown.compactMap(\.name.string) == ["Beta", "Alpha"])
    #expect(model.size(at: "/Beta.app") == 30)
    model.query = " alpha "
    #expect(model.shown.compactMap(\.name.string) == ["Alpha"])
    model.receive(JSON(["event": "sizes", "sizes": [40, 30]]))
    model.query = ""
    #expect(model.shown.compactMap(\.name.string) == ["Alpha", "Beta"])
    model.receive(JSON(["event": "sizes", "sizes": [5]]))
    #expect(model.size(at: "/Beta.app") == nil)
    #expect(model.shown.first?.name.string == "Alpha")
    model.receive(JSON(["event": "apps", "apps": [["name": "Gamma", "path": "/Gamma.app"]]]))
    #expect(model.shown.compactMap(\.name.string) == ["Gamma"])
    #expect(model.size(at: "/Alpha.app") == nil)
}
