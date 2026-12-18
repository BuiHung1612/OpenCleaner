import SwiftUI
import Testing
@testable import OpenCleaner

// Pure fixtures: no windows, scans, indexed folders, or real Trash.
struct ReviewRowInteractionTests {
    private func command(_ key: KeyEquivalent, _ modifiers: EventModifiers = [], focused: Bool = true,
                         editing: Bool = false, previewing: Bool = false, select: Bool = true,
                         open: Bool = false, preview: Bool = true) -> ReviewRowKey? {
        ReviewRowKey.resolve(key, modifiers: modifiers, focused: focused, editing: editing,
                             presentingPreview: previewing, canSelect: select, canOpen: open, canPreview: preview)
    }

    @Test func spaceSelectsOnlyTheFocusedReviewRow() {
        #expect(command(.space) == .toggle)
        #expect(command(.space, .capsLock) == .toggle)
        #expect(command(.space, .shift) == nil)
        #expect(command(.space, select: false) == nil)
        #expect(command(.space, focused: false) == nil)
        #expect(command(.space, editing: true) == nil)
        #expect(command(.space, previewing: true) == nil)
    }

    @Test func quickLookAndOpenNeverSelectOrDelete() {
        #expect(command("y", .command) == .preview)
        #expect(command("y", .command, focused: false) == nil)
        #expect(command("y", .command, editing: true) == nil)
        #expect(command("y", .command, preview: false) == nil)
        #expect(command("y") == nil)
        #expect(command(.return) == nil)
        #expect(command(.return, open: true) == .open)
        #expect(command(.delete, open: true) == nil)
        for path in ["", "/", "relative", "\0summary"] { #expect(ReviewRowKey.previewURL(path) == nil) }
    }

    private func entry(_ fields: [String: Any] = [:]) -> SpaceEntry {
        let base: [String: Any] = ["name": "Fixture", "path": "/fixture", "is_dir": true,
                                   "selectable": true, "trash_token": "stamp", "scan_status": "complete"]
        return SpaceEntry(JSON(base.merging(fields) { _, new in new }))
    }

    @Test func actionsMatchTheRealRowAndTheEngineToken() {
        func row(_ fields: [String: Any], _ navigation: Bool = true, _ selection: Bool = true) -> SpaceRowControls {
            SpaceRowControls(entry(fields), allowsNavigation: navigation, allowsSelection: selection)
        }
        let aggregate = row(["rest": true]) // even malformed input must not offer actions
        #expect(aggregate.summary && !aggregate.canSelect && !aggregate.canOpen && aggregate.previewURL == nil)
        let protected = row(["trash_token": NSNull()])
        #expect(!protected.summary && !protected.canSelect && protected.canOpen && protected.previewURL?.path == "/fixture")
        #expect(protected.spokenValue(selected: false).contains(String(localized: "Selection unavailable")))
        let file = row(["is_dir": false]); #expect(file.canSelect && !file.canOpen && file.previewURL != nil)
        let measuring = row(["scan_status": "scanning"], true, false)
        #expect(!measuring.canSelect && measuring.canOpen && measuring.detail == String(localized: "Measuring…"))
        let locked = row([:], false, false)
        #expect(!locked.canSelect && !locked.canOpen && locked.previewURL == nil)
        #expect(locked.spokenValue(selected: true).contains(String(localized: "Selected")))
    }

    @Test func partialOrDeniedMeasurementIsNotHiddenByTheSafeToCleanLabel() {
        let denied = SpaceRowControls(entry(["denied": true, "cleanable": true, "scan_status": "partial"]),
                                      allowsNavigation: true, allowsSelection: true)
        let partial = SpaceRowControls(entry(["cleanable": true, "scan_status": "partial"]),
                                       allowsNavigation: true, allowsSelection: true)
        #expect(denied.lowerBound && !denied.completeAndCleanable && denied.canSelect)
        #expect(!partial.completeAndCleanable && partial.canSelect)
        #expect(denied.spokenValue(selected: true).contains(String(localized: "Partly measured: some folders can't be read")))
        #expect(partial.spokenValue(selected: false).contains(String(localized: "Partly measured")))
        #expect(partial.spokenValue(selected: false).contains(String(localized: "Not selected")))
    }
}
