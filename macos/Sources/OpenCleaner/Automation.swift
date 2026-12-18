//! Automation while the app is open: scheduled System Junk cleaning, the low disk alert and the
//! Trash / Downloads watch. Checked on launch, free space every minute, the rest every hour.
//! No launchd agent and no menu bar item: nothing runs when the app is quit.

import AppKit
import SwiftUI
import UserNotifications

/// The pure parts, tested in AutomationTests.
enum AutoClean {
    /// Rules an unattended clean may touch: selected by default, something to remove, never the Trash.
    static func safeRules(_ plan: JSON) -> [JSON] {
        plan.groups.array.flatMap(\.rules.array).filter {
            $0.default.bool && $0.status.string == "ready" && $0.id.string != nil
                && $0.id.string != "trash" && $0.group.string != "trash"
        }
    }

    struct Selection: Equatable {
        let plan: Int
        let rules: [String]
        let bytes: Double
    }

    struct Summary: Equatable {
        let freedBytes: Double
        let removed: Int
        let skipped: Int
        let failed: Int
        let cancelled: Bool

        var complete: Bool { !cancelled && skipped == 0 && failed == 0 }

        var title: String {
            if cancelled { return String(localized: "Cleaning stopped") }
            if !complete { return String(localized: "Cleaning finished with issues") }
            if removed == 0 { return String(localized: "Nothing was removed") }
            return String(localized: "Freed \(bytes(freedBytes))")
        }

        var detail: String {
            String(localized: "\(bytes(freedBytes)) freed. \(removed) removed, \(skipped) skipped, \(failed) failed.")
        }
    }

    struct JobError: LocalizedError {
        let errorDescription: String?
        init(_ detail: String) { errorDescription = detail }
    }

    /// Engine.run finishes the Swift stream on "done"; progress is never a replacement for a final result.
    private static func terminal(in events: AsyncStream<JSON>, named name: String, missing: String) async throws -> JSON {
        var result: JSON?
        for await event in events {
            if event.event.string == "error" || event.error.string != nil {
                throw JobError(event.error.string ?? missing)
            }
            if event.event.string == name { result = event }
        }
        try Task.checkCancellation()
        guard let result else { throw JobError(missing) }
        return result
    }

    /// nil means a complete, valid plan with no eligible default rules, not a failed scan.
    static func selection(from events: AsyncStream<JSON>) async throws -> Selection? {
        let missing = String(localized: "The scan did not finish.")
        let plan = try await terminal(in: events, named: "plan", missing: missing)
        if plan.cancelled.bool { throw CancellationError() }
        guard plan.cancelled.raw as? Bool == false, !plan.cached.bool,
              let id = plan.plan.double.flatMap(Int.init(exactly:)), id > 0,
              plan.groups.raw is [Any],
              plan.groups.array.allSatisfy({ group in
                  guard let groupID = group.id.raw as? String, group.rules.raw is [Any] else { return false }
                  return group.rules.array.allSatisfy { rule in
                      rule.group.string == groupID && !(rule.id.raw as? String ?? "").isEmpty
                          && rule.default.raw is Bool && ["ready", "in_use", "empty"].contains(rule.status.string ?? "")
                          && rule.bytes.double.map { $0.isFinite && $0 >= 0 } == true
                  }
              }) else { throw JobError(missing) }
        let rules = safeRules(plan)
        guard !rules.isEmpty else { return nil }
        return Selection(plan: id, rules: rules.compactMap(\.id.string), bytes: rules.compactMap(\.bytes.double).reduce(0, +))
    }

    static func summary(from events: AsyncStream<JSON>) async throws -> Summary {
        let missing = String(localized: "The engine did not confirm the result. Check History before cleaning again.")
        let result = try await terminal(in: events, named: "cleaned", missing: missing)
        func count(_ json: JSON) -> Int? { json.double.flatMap(Int.init(exactly:)).flatMap { $0 >= 0 ? $0 : nil } }
        guard let bytes = result.bytes.double, bytes.isFinite, bytes >= 0,
              let removed = count(result.removed), let skipped = count(result.skipped), let failed = count(result.failed),
              let cancelled = result.cancelled.raw as? Bool else { throw JobError(missing) }
        return .init(freedBytes: bytes, removed: removed, skipped: skipped, failed: failed, cancelled: cancelled)
    }

    static func isDue(last: Date?, now: Date, monthly: Bool, calendar: Calendar = .current) -> Bool {
        guard let last, let next = calendar.date(byAdding: monthly ? .month : .weekOfYear, value: 1, to: last) else { return true }
        return now >= next
    }

    /// One alert per dip below `threshold`; armed again once free space is 2 GB above it.
    static func lowDisk(free: Double, threshold: Double, notified: Bool) -> (post: Bool, notified: Bool) {
        if free < threshold { return (!notified, true) }
        return (false, free > threshold + 2e9 ? false : notified)
    }
}

@MainActor
final class Automation: ObservableObject {
    static let shared = Automation()

    static let autoCleanKey = "autoClean", periodKey = "autoCleanPeriod", lastCleanKey = "autoCleanLast"
    private static let lastAttemptKey = "autoCleanLastAttempt"
    static let lowDiskKey = "lowDiskAlert", lowDiskGBKey = "lowDiskGB", lowDiskNotifiedKey = "lowDiskNotified"
    static let watchKey = "watchFolders", watchGBKey = "watchGB"
    static let menuBarKey = "showMenuBar"

    @Published private(set) var busy = false
    /// The page the main window should show next (set by a notification click).
    @Published var openModule: Module?
    private var loop: Task<Void, Never>?
    private let defaults = UserDefaults.standard

    func start() {
        guard loop == nil else { return }
        defaults.register(defaults: [Self.lowDiskKey: true, Self.lowDiskGBKey: 10, Self.watchGBKey: 5, Self.periodKey: "weekly"])
        loop = Task {
            var hourly = Date.distantPast
            while !Task.isCancelled {
                await updateFree()
                if Date().timeIntervalSince(hourly) >= 3600 {
                    hourly = Date()
                    Task { await runScheduleIfDue() }
                    Task { await watchFolders() }
                }
                try? await Task.sleep(for: .seconds(60), tolerance: .seconds(15))  // lets macOS batch the wakeup
            }
        }
    }

    func show(_ module: Module?) {
        openModule = module
        NSApp.activate()
        NSApp.windows.first { $0.identifier?.rawValue.contains("main") == true }?.makeKeyAndOrderFront(nil)
    }

    func updateFree() async {
        let free = await Task.detached {
            (try? URL(fileURLWithPath: "/").resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]))?
                .volumeAvailableCapacityForImportantUsage.map(Double.init)
        }.value
        guard let free, defaults.bool(forKey: Self.lowDiskKey) else { return }
        let step = AutoClean.lowDisk(free: free, threshold: Double(defaults.integer(forKey: Self.lowDiskGBKey)) * 1e9,
                                     notified: defaults.bool(forKey: Self.lowDiskNotifiedKey))
        defaults.set(step.notified, forKey: Self.lowDiskNotifiedKey)
        if step.post {
            Self.notify(String(localized: "Your startup disk is almost full"),
                        String(localized: "\(bytes(free)) free. Click to clean System Junk."), info: ["module": "clean"])
        }
    }

    func runScheduleIfDue() async {
        let lastAttempt = defaults.object(forKey: Self.lastAttemptKey) as? Date ?? defaults.object(forKey: Self.lastCleanKey) as? Date
        guard defaults.bool(forKey: Self.autoCleanKey), !busy,
              AutoClean.isDue(last: lastAttempt, now: Date(), monthly: defaults.string(forKey: Self.periodKey) == "monthly") else { return }
        busy = true
        defer { busy = false }
        // An unsuccessful attempt shouldn't spam hourly, but it isn't a successful clean either.
        defaults.set(Date(), forKey: Self.lastAttemptKey)
        do {
            if let found = try await AutoClean.selection(from: Engine.run(["op": "scan"])) {
                guard await finish(found, manual: false) else { return }
            }
            defaults.set(Date(), forKey: Self.lastCleanKey)
        } catch is CancellationError {
            // No cleaning was started, and no successful run is recorded.
        } catch {
            Self.notify(String(localized: "System Junk scan failed"), error.localizedDescription)
        }
    }

    /// The menu's "Clean System Junk…": scan, show the size, clean only after OK.
    func cleanNow() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        let found: AutoClean.Selection
        do {
            guard let selection = try await AutoClean.selection(from: Engine.run(["op": "scan"])) else {
                return Self.report(String(localized: "Nothing to clean"), String(localized: "No eligible default items were found."), manual: true)
            }
            found = selection
        } catch is CancellationError {
            return Self.report(String(localized: "Scan stopped"), String(localized: "No cleaning was started."), manual: true)
        } catch {
            return Self.report(String(localized: "System Junk scan failed"), error.localizedDescription, manual: true)
        }
        NSApp.activate()
        let alert = NSAlert()
        alert.messageText = String(localized: "Remove \(bytes(found.bytes)) of junk? This cannot be undone.")
        alert.informativeText = String(localized: "Only the items selected by default. The Trash is not emptied.")
        alert.addButton(withTitle: String(localized: "Clean"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        _ = await finish(found, manual: true)
    }

    private func finish(_ found: AutoClean.Selection, manual: Bool) async -> Bool {
        do {
            let summary = try await AutoClean.summary(from: Engine.run(["op": "clean", "plan": found.plan, "rules": found.rules]))
            Self.report(summary.title, summary.detail, manual: manual)
            await updateFree()
            return summary.complete
        } catch is CancellationError {
            Self.report(String(localized: "Cleaning stopped"),
                        String(localized: "The engine did not confirm the result. Check History before cleaning again."), manual: manual)
            return false
        } catch {
            Self.report(String(localized: "Cleaning failed"), error.localizedDescription, manual: manual)
            return false
        }
    }

    /// An explicitly requested result remains visible even with macOS notifications turned off.
    private static func report(_ title: String, _ detail: String, manual: Bool) {
        if manual {
            NSApp.activate()
            let alert = NSAlert()
            alert.messageText = title
            alert.informativeText = detail
            alert.runModal()
        } else {
            notify(title, detail)
        }
    }

    /// Once a week at most per folder.
    func watchFolders() async {
        guard defaults.bool(forKey: Self.watchKey) else { return }
        let home = FileManager.default.homeDirectoryForCurrentUser
        let due = [".Trash", "Downloads"].map { home.appendingPathComponent($0).path }.filter {
            (defaults.object(forKey: "watchNotified." + $0) as? Date).map { Date().timeIntervalSince($0) >= 7 * 86400 } ?? true
        }
        guard !due.isEmpty else { return }
        let limit = Double(defaults.integer(forKey: Self.watchGBKey)) * 1e9
        var sizes: [String: Double] = [:]
        // engine job thread, not the main thread
        for await event in Engine.run(["op": "size", "paths": due]) {
            if let path = event.path.string, let b = event.report.bytes.double { sizes[path] = b }
        }
        for (path, size) in sizes where size > limit {
            defaults.set(Date(), forKey: "watchNotified." + path)
            let title = path.hasSuffix(".Trash")
                ? String(localized: "The Trash holds \(bytes(size))")
                : String(localized: "Downloads holds \(bytes(size))")
            Self.notify(title, String(localized: "Click to review it."), info: ["path": path])
        }
    }

    nonisolated static func notify(_ title: String, _ body: String, info: [String: String] = [:]) {
        guard Bundle.main.bundleIdentifier != nil else { return } // `swift run`: no bundle, no notifications
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { ok, _ in
            guard ok else { return }
            let content = UNMutableNotificationContent()
            content.title = title
            content.body = body
            content.userInfo = info
            UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil))
        }
    }
}

/// Starts automation at launch, routes notification clicks.
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        if Bundle.main.bundleIdentifier != nil { UNUserNotificationCenter.current().delegate = self }
        Task { @MainActor in Automation.shared.start() }
    }

    /// The menu bar item keeps the app (and its schedule) running after the window closes.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        !(UserDefaults.standard.object(forKey: Automation.menuBarKey) as? Bool ?? true)
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                withCompletionHandler done: @escaping (UNNotificationPresentationOptions) -> Void) {
        done([.banner, .sound])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                withCompletionHandler done: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let module = info["module"] as? String
        let path = info["path"] as? String
        Task { @MainActor in
            if let path { NSWorkspace.shared.open(URL(fileURLWithPath: path)) } else { Automation.shared.show(module.map { .tool($0) }) }
            done()
        }
    }
}

// MARK: settings

struct AutomationSettings: View {
    @AppStorage(Automation.autoCleanKey) private var autoClean = false
    @AppStorage(Automation.periodKey) private var period = "weekly"
    @AppStorage(Automation.lowDiskKey) private var lowDisk = true
    @AppStorage(Automation.lowDiskGBKey) private var lowDiskGB = 10
    @AppStorage(Automation.watchKey) private var watch = false
    @AppStorage(Automation.watchGBKey) private var watchGB = 5

    var body: some View {
        Form {
            Section {
                HStack(spacing: 14) {
                    Art(id: "schedule", symbol: "calendar.badge.clock", size: 56).accessibilityHidden(true)
                    Toggle(String(localized: "Clean automatically"), isOn: $autoClean)
                }
                Picker(String(localized: "How often"), selection: $period) {
                    Text("Weekly").tag("weekly")
                    Text("Monthly").tag("monthly")
                }
                .disabled(!autoClean)
            } footer: {
                Note("Runs System Junk while OpenCleaner is open, removing only the items selected by default. The Trash is never emptied.")
            }
            Section {
                Toggle(String(localized: "Warn when the startup disk is almost full"), isOn: $lowDisk)
                Picker(String(localized: "Below"), selection: $lowDiskGB) {
                    ForEach([5, 10, 20, 50], id: \.self) { Text("\($0) GB").tag($0) }
                }
                .disabled(!lowDisk)
                Toggle(String(localized: "Watch the Trash and Downloads"), isOn: $watch)
                Picker(String(localized: "Larger than"), selection: $watchGB) {
                    ForEach([1, 2, 5, 10, 20], id: \.self) { Text("\($0) GB").tag($0) }
                }
                .disabled(!watch)
            } header: {
                Text("Alerts")
            } footer: {
                Note("Checked while OpenCleaner is open.")
            }
        }
        .formStyle(.grouped)
        .fixedSize(horizontal: false, vertical: true)
        .scrollIndicators(.hidden)  // each tab fits its window
    }
}
