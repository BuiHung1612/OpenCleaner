import Testing
@testable import OpenCleaner

@Test func undoReceiptsAreExactAndPartialSuccessCanBeRetried() {
    let a = TrashReceipt(from: "/one", to: "/.Trash/one")
    let b = TrashReceipt(from: "/two", to: "/.Trash/two")
    let decoded = TrashReceipt.parse(JSON([
        ["from": a.from, "to": a.to], ["from": b.from, "to": b.to],
        ["from": a.from, "to": a.to], ["from": ""]
    ]))
    #expect(decoded == [a, b])
    let partial = TrashReceipt.summarize(JSON(["ok": true, "results": ["ok", "occupied"]]), for: decoded)
    #expect(partial.remaining == [b] && partial.restored == 1 && partial.failure == "occupied")
    #expect(partial.detailedErrors == ["/two: occupied"])
    let malformed = TrashReceipt.summarize(JSON(["ok": true, "results": ["ok"]]), for: decoded)
    #expect(malformed.remaining == decoded && malformed.restored == 0)
    #expect(malformed.detailedErrors == malformed.errors)
}
