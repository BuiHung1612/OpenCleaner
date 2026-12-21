import AppKit
import SwiftUI
import Testing
@testable import OpenCleaner

@MainActor
private func popupImage<V: View>(_ body: V, width: CGFloat, height: CGFloat, palette: [Color] = [Color(hex: "#366B22"), Color(hex: "#123D3A")], scheme: ColorScheme = .light) throws -> NSBitmapImageRep {
    let renderer = ImageRenderer(content: body
        .frame(width: width, height: height, alignment: .topLeading)
        .background(.white)
        .foregroundStyle(.white)
        .tint(.white)
        .environment(\.colorScheme, scheme)
        .environment(\.popupPalette, palette))
    return NSBitmapImageRep(cgImage: try #require(renderer.cgImage))
}

@MainActor
private func whiteInk(_ image: NSBitmapImageRep, x: Range<Int>, y: Range<Int>) -> Int {
    var count = 0
    for row in y {
        for column in x {
            if let color = image.colorAt(x: column, y: row)?.usingColorSpace(.deviceRGB),
               min(color.redComponent, color.greenComponent, color.blueComponent) > 0.78 {
                count += 1
            }
        }
    }
    return count
}

@MainActor
@Test func removalConfirmationHasReadableTitleWhenInheritingProjectJunkTheme() throws {
    let dialog = RemovalReviewSheet(title: "Permanently delete 2 selected items?",
        detail: "Deleted folders skip the Trash.", targets: ["/fixture/node_modules", "/fixture/.build"],
        actionTitle: "Delete Permanently", current: true, cancel: {}, confirm: {})
    let image = try popupImage(dialog, width: 540, height: 420)
    try assertThemedTitle(image, x: 20..<380, y: 20..<46)
}

@MainActor
@Test func spaceLensConfirmationHasReadableTitleWhenInheritingWhite() throws {
    let path = "/fixture/ready"
    let entry = SpaceEntry(JSON(["path": path, "name": "ready", "selectable": true,
                                "trash_token": "fixture", "size": 1024]))
    let reply = JSON(data: try JSONSerialization.data(withJSONObject: ["ok": true, "items": [["path": path, "trash_token": "fixture", "ready": true]]]))
    let review = try #require(SpaceTrashReview(reply: reply, generation: UUID(),
                                               selection: [path: "fixture"], entries: [entry]))
    let image = try popupImage(SpaceTrashReviewSheet(review: review, current: true, checking: false,
                                                    cancel: {}, recheck: {}, confirm: {}),
                               width: 540, height: 430)
    try assertThemedTitle(image, x: 20..<370, y: 20..<47)
}


@MainActor
private func assertThemedTitle(_ image: NSBitmapImageRep, x: Range<Int>, y: Range<Int>) throws {
    let surface = try #require(image.colorAt(x: 8, y: 8)?.usingColorSpace(.deviceRGB))
    #expect(max(surface.redComponent, surface.greenComponent, surface.blueComponent) < 0.68,
            "The sheet must paint a dark module-colored background, not white")
    #expect(whiteInk(image, x: x, y: y) > 100, "The heading must remain readable on that background")
}

@MainActor
@Test func confirmationIsCompactAndUsesAppPaletteInEitherSystemAppearance() throws {
    let view = CleanerConfirmationSheet(title: "Permanently delete 2 build folders?",
                                        detail: "The Trash is skipped.", actionTitle: "Delete Permanently",
                                        cancel: {}, confirm: {})
    let palette = Module.tool("purge").palette
    let fit = try #require(ImageRenderer(content: view.environment(\.popupPalette, palette)).cgImage)
    #expect(fit.height < 200, "A final confirmation must not reserve a tall file list")
    let greenLight = try popupImage(view, width: 490, height: 170, palette: palette, scheme: .light)
    let greenDark = try popupImage(view, width: 490, height: 170, palette: palette, scheme: .dark)
    let blue = try popupImage(view, width: 490, height: 170, palette: Module.dashboard.palette)
    func rgb(_ image: NSBitmapImageRep) throws -> NSColor {
        try #require(image.colorAt(x: 8, y: 8)?.usingColorSpace(.deviceRGB))
    }
    let g = try rgb(greenLight), d = try rgb(greenDark), b = try rgb(blue)
    #expect(abs(g.greenComponent - d.greenComponent) < 0.02)
    #expect(g.greenComponent > g.blueComponent)
    #expect(b.blueComponent > b.greenComponent)
}

@MainActor
@Test func firstRunSheetUsesTheAppPopupPalette() throws {
    _ = NSApplication.shared
    let image = try popupImage(Welcome(permissions: PermissionsSettings(readNotifications: { nil })), width: 640, height: 570)
    try assertThemedTitle(image, x: 95..<430, y: 24..<67)
}


@MainActor
@Test func storageGoalReviewHasReadableHeaderInTheSystemJunkTheme() throws {
    let tool = try #require(Tools.all.first { $0.id == "clean" })
    let content = StorageGoalReviewSheet(tool: tool, model: JunkModel(), close: {})
    let image = try popupImage(content, width: 600, height: 500)
    try assertThemedTitle(image, x: 22..<390, y: 14..<38)
}
