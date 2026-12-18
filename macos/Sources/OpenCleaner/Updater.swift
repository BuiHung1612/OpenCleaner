//! Self-update from GitHub Releases, same flow as VKeyEngine: check 10 s after launch and then
//! daily (can be turned off), ask, download the release disk image, copy the app out and verify it, move the old
//! bundle to the Trash, put the new one in its place and reopen the app once this process has quit.
//! An ad-hoc signed copy has no identity to check an update against, so it only opens the release page.

import AppKit
import Foundation
import SwiftUI

enum Updater {
    static let repo = "BuiHung1612/OpenCleaner"
    static let asset = "OpenCleaner.dmg"
    static let releasesPage = URL(string: "https://github.com/\(repo)/releases/latest")!
    static let autoKey = "checkUpdates"
    @MainActor static let checks = UpdateCheckState()

    static var current: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
    }

    /// Only a real .app can replace itself; `swift run` builds skip all of this.
    /// A shipped app: not `swift run`, and not a local "OpenCleaner Dev" build (those must
    /// never offer to replace themselves with a release).
    static var installed: Bool {
        Bundle.main.bundleURL.pathExtension == "app" && !(Bundle.main.bundleIdentifier ?? "").hasSuffix(".dev")
    }

    @MainActor static func startAutomaticChecks() {
        guard installed else { return }
        Task {
            try? await Task.sleep(for: .seconds(10))
            while true {
                if UserDefaults.standard.object(forKey: autoKey) as? Bool ?? true { await check(manual: false) }
                try? await Task.sleep(for: .seconds(24 * 3600))
            }
        }
    }

    struct Release: Equatable {
        let version: String
        let download: URL?
    }

    static func latest() async throws -> Release? {
        var request = URLRequest(url: URL(string: "https://api.github.com/repos/\(repo)/releases/latest")!)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("OpenCleaner", forHTTPHeaderField: "User-Agent")
        let (data, response) = try await URLSession.shared.data(for: request)
        return try latestResponse(statusCode: (response as? HTTPURLResponse)?.statusCode, data: data)
    }

    /// Only a 404 at the public latest-release endpoint means no public release was found.
    static func latestResponse(statusCode: Int?, data: Data) throws -> Release? {
        guard let statusCode else { throw Failure(String(localized: "Unexpected reply from GitHub.")) }
        if statusCode == 404 { return nil }
        guard statusCode == 200 else { throw Failure(String(localized: "GitHub returned HTTP \(statusCode). Please try again later.")) }
        guard let release = release(from: JSON(data: data)) else { throw Failure(String(localized: "Unexpected reply from GitHub.")) }
        return release
    }

    /// The version and macOS disk image of a `releases/latest` reply.
    static func release(from json: JSON) -> Release? {
        guard let tag = json.tag_name.raw as? String else { return nil }
        let version = tag.hasPrefix("v") ? String(tag.dropFirst()) : tag
        guard !version.isEmpty,
              version.split(separator: ".", omittingEmptySubsequences: false).allSatisfy({ part in
                  !part.isEmpty && part.allSatisfy { $0.isASCII && $0.isNumber } && Int(part) != nil
              }) else { return nil }
        let url = json.assets.array.first { $0.name.string == asset }?.browser_download_url.string.flatMap(URL.init(string:))
        return Release(version: version, download: url)
    }

    /// "1.0.10" is newer than "1.0.9".
    static func isNewer(_ remote: String, than local: String) -> Bool {
        let r = remote.split(separator: ".").map { Int($0) ?? 0 }, l = local.split(separator: ".").map { Int($0) ?? 0 }
        for i in 0..<max(r.count, l.count) {
            let a = i < r.count ? r[i] : 0, b = i < l.count ? l[i] : 0
            if a != b { return a > b }
        }
        return false
    }

    @MainActor static func check(manual: Bool, showResultInSettings: Bool = false) async {
        guard checks.begin() else { return }
        defer { checks.end() }
        do {
            let release = try await latest()
            checks.status = .result(release, installed: current)
            guard case .available = checks.status, let release else {
                if manual && !showResultInSettings, let message = checks.status.message {
                    alert(String(localized: "Software update"), message)
                }
                return
            }
            let download = installed && signer(of: Bundle.main.bundleURL)?.adHoc == false ? release.download : nil
            let ask = NSAlert()
            ask.messageText = String(localized: "OpenCleaner \(release.version) is available")
            if download != nil {
                ask.informativeText = String(localized: "You have \(current). Download and install it now? OpenCleaner will restart.")
                ask.addButton(withTitle: String(localized: "Install and Relaunch"))
            } else {
                ask.informativeText = String(localized: "You have \(current). Download the new version from the release page.")
                ask.addButton(withTitle: String(localized: "Open Release Page"))
            }
            ask.addButton(withTitle: String(localized: "Later"))
            guard ask.runModal() == .alertFirstButtonReturn else { return }
            guard let url = download else {
                NSWorkspace.shared.open(releasesPage)
                return
            }
            let progress = UpdateProgress.shared
            progress.show(version: release.version)
            defer { progress.close() }
            try await install(from: url, progress: progress)
            NSApp.terminate(nil)
        } catch is CancellationError {
            // Cancelling the download leaves the verified release available.
        } catch let e as URLError where e.code == .cancelled {
        } catch let error as InstallFailure {
            alert(String(localized: "Couldn't update"), error.localizedDescription)
            NSWorkspace.shared.open(releasesPage)
        } catch {
            checks.status = .unavailable(error.localizedDescription)
            if manual && !showResultInSettings {
                alert(String(localized: "Couldn't check for updates"), error.localizedDescription)
            }
        }
    }

    struct Failure: LocalizedError {
        let errorDescription: String?
        init(_ message: String) { errorDescription = message }
    }

    /// Wraps install errors so they are reported even for automatic checks (the user said yes).
    struct InstallFailure: LocalizedError {
        let errorDescription: String?
    }

    /// Downloads and unpacks the new app, checks it, swaps the bundles (old one to the Trash) and
    /// starts a script that reopens the app once we have quit.
    @MainActor static func install(from url: URL, progress: UpdateProgress? = nil) async throws {
        do {
            let app = Bundle.main.bundleURL
            let parent = app.deletingLastPathComponent()
            guard FileManager.default.isWritableFile(atPath: parent.path) else {
                throw Failure(String(localized: "Can't write to \(parent.path). Move OpenCleaner to Applications and try again."))
            }
            let dir = FileManager.default.temporaryDirectory.appendingPathComponent("opencleaner-update")
            try? FileManager.default.removeItem(at: dir)
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let tracker = DownloadTracker()
            let watching = Task { @MainActor in
                // the download's own counters, a few times a second, into the progress window
                while !Task.isCancelled {
                    if let task = tracker.task {
                        progress?.task = task
                        progress?.done = task.countOfBytesReceived
                        progress?.total = task.countOfBytesExpectedToReceive
                    }
                    try? await Task.sleep(for: .milliseconds(150))
                }
            }
            defer { watching.cancel() }
            let (downloaded, _) = try await URLSession.shared.download(from: url, delegate: tracker)
            if progress?.cancelled == true { throw CancellationError() }
            progress?.installing = true
            let image = dir.appendingPathComponent(asset)
            try FileManager.default.moveItem(at: downloaded, to: image)
            // copy the app out of the disk image, then let the image go
            let mount = dir.appendingPathComponent("mount")
            let newApp = dir.appendingPathComponent("OpenCleaner.app")
            let attached = run("/usr/bin/hdiutil", ["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint", mount.path, image.path]) != nil
            let copied = attached && run("/usr/bin/ditto", [mount.appendingPathComponent("OpenCleaner.app").path, newApp.path]) != nil
            if attached { _ = run("/usr/bin/hdiutil", ["detach", "-force", mount.path]) }
            guard copied, FileManager.default.fileExists(atPath: newApp.appendingPathComponent("Contents/MacOS/OpenCleaner").path)
            else { throw Failure(String(localized: "The download is damaged.")) }
            guard Bundle(url: newApp)?.bundleIdentifier == Bundle.main.bundleIdentifier else {
                throw Failure(String(localized: "The download is not signed by OpenCleaner. It was not installed."))
            }
            try verifySameSigner(current: app, new: newApp)

            // a running app's bundle can be moved; this process keeps its open files until it quits
            var trashed: NSURL?
            try FileManager.default.trashItem(at: app, resultingItemURL: &trashed)
            do {
                try FileManager.default.moveItem(at: newApp, to: app)
            } catch {
                if let trashed { try? FileManager.default.moveItem(at: trashed as URL, to: app) }
                throw error
            }

            let p = Process()
            p.executableURL = URL(fileURLWithPath: "/bin/sh")
            p.arguments = ["-c", #"while kill -0 "$1" 2>/dev/null; do sleep 0.2; done; open "$2""#,
                           "sh", String(ProcessInfo.processInfo.processIdentifier), app.path]
            try p.run() // a child of launchd once we quit, so it outlives us
        } catch let e as InstallFailure {
            throw e
        } catch let e as CancellationError {
            throw e  // Cancel: reported as nothing (check() ignores it), never as a failure
        } catch let e as URLError where e.code == .cancelled {
            throw e
        } catch {
            throw InstallFailure(errorDescription: error.localizedDescription)
        }
    }

    /// Who signed a bundle, from `codesign -dvv`: the certificate chain names and the Team ID
    /// ("not set" for a self-signed certificate). No authority at all means ad-hoc.
    struct Signer: Equatable {
        let authorities: [String]
        let team: String?
        var adHoc: Bool { authorities.isEmpty }
    }

    static func signer(fromCodesign text: String) -> Signer {
        let lines = text.split(separator: "\n")
        func values(_ key: String) -> [String] { lines.filter { $0.hasPrefix(key) }.map { String($0.dropFirst(key.count)) } }
        return Signer(authorities: values("Authority="), team: values("TeamIdentifier=").first)
    }

    static func signer(of app: URL) -> Signer? {
        run("/usr/bin/codesign", ["-dvv", app.path]).map(signer(fromCodesign:)) // -dvv lists the Authority lines
    }

    /// The update must be signed by the same identity as this app and satisfy its designated
    /// requirement (which pins the certificate, not just its name), so a tampered download can't replace it.
    static func verifySameSigner(current: URL, new: URL) throws {
        let notOurs = Failure(String(localized: "The download is not signed by OpenCleaner. It was not installed."))
        guard let mine = signer(of: current), !mine.adHoc,
              let out = run("/usr/bin/codesign", ["-d", "-r-", current.path]),
              let line = out.split(separator: "\n").first(where: { $0.hasPrefix("designated => ") })
        else { throw notOurs }
        let requirement = String(line.dropFirst("designated => ".count))
        guard signer(of: new) == mine,
              run("/usr/bin/codesign", ["--verify", "--deep", "--strict", "-R", "=" + requirement, new.path]) != nil
        else { throw notOurs }
    }

    /// stdout + stderr of a tool, or nil when it fails.
    @discardableResult
    static func run(_ tool: String, _ args: [String]) -> String? {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        let out = Pipe()
        p.standardOutput = out
        p.standardError = out
        guard (try? p.run()) != nil else { return nil }
        let data = out.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return p.terminationStatus == 0 ? String(decoding: data, as: UTF8.self) : nil
    }

    @MainActor static func alert(_ title: String, _ text: String) {
        let a = NSAlert()
        a.messageText = title
        a.informativeText = text
        a.runModal()
    }
}


/// The menu, Settings and scheduled checks share the same guard. Clear it even on errors or Cancel.
@MainActor @Observable
final class UpdateCheckState {
    enum Status: Equatable {
        case idle, checking, noPublishedRelease, current, available(String), unavailable(String)

        static func result(_ release: Updater.Release?, installed: String) -> Self {
            guard let release else { return .noPublishedRelease }
            return Updater.isNewer(release.version, than: installed) ? .available(release.version) : .current
        }

        var message: String? {
            switch self {
            case .idle: nil
            case .checking: String(localized: "Checking for updates…")
            case .noPublishedRelease: String(localized: "No public OpenCleaner release was found.")
            case .current: String(localized: "No newer release is available.")
            case .available(let version): String(localized: "OpenCleaner \(version) is available")
            case .unavailable(let reason): String(localized: "Couldn't check for updates: \(reason)")
            }
        }
    }

    private(set) var inFlight = false
    var status: Status = .idle

    func begin() -> Bool {
        guard !inFlight else { return false }
        inFlight = true
        status = .checking
        return true
    }

    func end() {
        if status == .checking { status = .idle }
        inFlight = false
    }
}

/// Hands over the download task as soon as URLSession creates it (for its byte counters).
final class DownloadTracker: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private var created: URLSessionTask?
    var task: URLSessionTask? { lock.withLock { created } }

    func urlSession(_ session: URLSession, didCreateTask task: URLSessionTask) {
        lock.withLock { created = task }
    }
}

/// The small window that shows an update downloading, with Cancel (as on Windows).
@MainActor @Observable
final class UpdateProgress {
    static let shared = UpdateProgress()
    var version = ""
    var done: Int64 = 0
    var total: Int64 = 0
    /// downloaded: checking the signature and swapping the app, no longer cancellable
    var installing = false
    private(set) var cancelled = false
    @ObservationIgnored var task: URLSessionTask?
    @ObservationIgnored private var panel: NSPanel?

    func show(version: String) {
        self.version = version
        (done, total, installing, cancelled) = (0, 0, false, false)
        let panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 380, height: 150),
                            styleMask: [.titled], backing: .buffered, defer: false)
        panel.title = "OpenCleaner"
        panel.contentViewController = NSHostingController(rootView: UpdateProgressView(model: self))
        panel.isReleasedWhenClosed = false
        panel.center()
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate()
        self.panel = panel
    }

    func cancel() {
        cancelled = true
        task?.cancel()
    }

    func close() {
        panel?.close()
        panel = nil
        task = nil
    }
}

struct UpdateProgressView: View {
    let model: UpdateProgress

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Downloading OpenCleaner \(model.version)").font(.headline)
            if model.installing || model.total <= 0 {
                ProgressView().progressViewStyle(.linear)
            } else {
                ProgressView(value: Double(model.done), total: Double(model.total))
            }
            HStack {
                Text(model.installing ? String(localized: "Checking and installing…")
                     : model.total > 0 ? String(localized: "\(bytes(Double(model.done))) of \(bytes(Double(model.total)))")
                     : String(localized: "Connecting…"))
                    .font(.callout).foregroundStyle(.secondary).monospacedDigit()
                Spacer()
                Button(String(localized: "Cancel")) { model.cancel() }
                    .keyboardShortcut(.cancelAction)
                    .disabled(model.installing)
            }
        }
        .padding(20)
        .frame(width: 380)
    }
}
