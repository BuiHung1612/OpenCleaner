import AppKit
import SwiftUI

/// Dashboard rows select what to inspect, never what to terminate.
struct ProcessReviewTarget: Identifiable, Equatable {
    let name: String
    let pid: Int32?
    let metric: Metric

    enum Metric { case cpu, memory }

    var id: String { "\(name):\(pid.map(String.init) ?? "group"):\(metric)" }

    init?(row: JSON, metric: Metric, grouped: Bool) {
        guard let name = row.name.raw as? String, !name.isEmpty else { return nil }
        let pid = row.pid.double.flatMap { Int32(exactly: $0) }.flatMap { $0 > 1 ? $0 : nil }
        guard grouped || pid != nil else { return nil }
        self.name = name
        self.pid = grouped ? nil : pid
        self.metric = metric
    }

    var request: [String: Any] {
        var request: [String: Any] = ["op": "hogs", "app": name]
        if let pid { request["pid"] = pid }
        return request
    }
}

struct ReviewedProcess: Identifiable, Equatable {
    struct ID: Hashable { let pid: Int32; let started: Int64 }
    let id: ID
    let name: String
    let canQuit: Bool
    let reasons: [String]
    let cpu: Double?
    let memory: Double?

    init?(_ json: JSON) {
        guard let pid = json.pid.double.flatMap({ Int32(exactly: $0) }), pid > 1,
              let started = json.started.double.flatMap({ Int64(exactly: $0) }), started > 0,
              let name = json.name.raw as? String else { return nil }
        id = .init(pid: pid, started: started)
        self.name = name
        canQuit = json.can_quit.bool
        reasons = json.reasons.strings
        cpu = ProcessReviewReading.nonnegative(json.cpu.double)
        memory = ProcessReviewReading.memoryBytes(json.memory_bytes.double)
    }

    func quitRequest(force: Bool) -> [String: Any] {
        ["op": "quit_process", "pid": id.pid, "started": id.started, "force": force]
    }
}

struct ProcessReviewReading: Equatable {
    let count: Int
    let cpu: Double?
    let memory: Double?
    let pressure: String?

    init?(report: JSON) {
        guard report.ok.bool, let count = report.scope.count.double.flatMap({ Int(exactly: $0) }), count >= 0 else { return nil }
        self.count = count
        cpu = Self.nonnegative(report.scope.cpu.double)
        memory = Self.memoryBytes(report.scope.memory_bytes.double)
        pressure = report.scope.pressure.string
    }

    static func nonnegative(_ value: Double?) -> Double? {
        value.flatMap { $0.isFinite && $0 >= 0 ? $0 : nil }
    }

    static func memoryBytes(_ value: Double?) -> Double? {
        nonnegative(value).flatMap { Int64(exactly: $0) == nil ? nil : $0 }
    }

    var pressureLabel: String {
        switch pressure {
        case "normal": String(localized: "Normal")
        case "warning": String(localized: "High")
        case "critical": String(localized: "Critical")
        default: "—"
        }
    }
}

@MainActor @Observable
final class ProcessReviewModel {
    enum Action {
        case process(ReviewedProcess, force: Bool)
        case application(ReviewedProcess)

        var process: ReviewedProcess {
            switch self { case .process(let process, _), .application(let process): process }
        }

        var force: Bool {
            if case .process(_, let force) = self { return force }
            return false
        }
    }

    enum Outcome { case exited, stillRunning, failed(String) }
    let target: ProcessReviewTarget
    private let ask: ([String: Any]) async -> JSON
    private let quitApplication: (ReviewedProcess, ProcessReviewTarget) async -> Outcome
    private let settle: () async -> Void
    private(set) var rows: [ReviewedProcess] = []
    private(set) var current: ProcessReviewReading?
    private(set) var before: ProcessReviewReading?
    private(set) var after: ProcessReviewReading?
    private(set) var busy = false
    private(set) var error: String?
    private(set) var feedback: String?
    private(set) var forceCandidate: ReviewedProcess?

    init(target: ProcessReviewTarget, ask: @escaping ([String: Any]) async -> JSON = { await Engine.ask($0) },
         quitApplication: @escaping (ReviewedProcess, ProcessReviewTarget) async -> Outcome = { await ProcessReviewModel.quitGUI($0, $1) },
         settle: @escaping () async -> Void = { try? await Task.sleep(for: .milliseconds(750)) }) {
        self.target = target
        self.ask = ask
        self.quitApplication = quitApplication
        self.settle = settle
    }

    func refresh() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        error = nil
        let reading = await read()
        if before != nil { after = reading }
    }

    @discardableResult
    func perform(_ action: Action) async -> Bool {
        guard !busy else { return false }
        let process = action.process
        // Force is available only after a polite request timed out for this exact instance.
        if action.force, forceCandidate?.id != process.id { return false }
        busy = true
        defer { busy = false }
        error = nil
        feedback = nil
        forceCandidate = nil
        before = nil
        after = nil
        guard let baseline = await read(),
              rows.contains(where: { $0.id == process.id && $0.canQuit }),
              !Task.isCancelled else {
            error = error ?? String(localized: "This process is no longer available to quit.")
            return false
        }
        let outcome: Outcome
        switch action {
        case .application:
            outcome = await quitApplication(process, target)
        case .process(_, let force):
            guard !Self.requiresAppQuit(process, target) else {
                error = String(localized: "Quit this app normally. Its process cannot be stopped here.")
                return false
            }
            let result = await ask(process.quitRequest(force: force))
            switch (result.ok.bool, result.outcome.string) {
            case (true, "exited"): outcome = .exited
            case (true, "still_running"): outcome = .stillRunning
            default: outcome = .failed(result.error.string ?? String(localized: "The engine did not answer."))
            }
        }
        switch outcome {
        case .exited:
            before = baseline
            feedback = String(localized: "Quit confirmed.")
            await settle()
            after = await read()
            return true
        case .stillRunning:
            feedback = String(localized: "It is still running. Check the app for a save prompt or try again.")
            if case .process(_, false) = action { forceCandidate = process }
            return false
        case .failed(let error):
            self.error = error
            return false
        }
    }

    private func read() async -> ProcessReviewReading? {
        let report = await ask(target.request)
        guard let reading = ProcessReviewReading(report: report) else {
            rows = []
            current = nil
            error = report.error.string ?? String(localized: "Could not read this process. Refresh and try again.")
            return nil
        }
        rows = report.findings.array.compactMap(ReviewedProcess.init)
        current = reading
        return reading
    }

    static func runningGUIGroup(_ target: ProcessReviewTarget) -> Bool {
        target.pid == nil && NSWorkspace.shared.runningApplications.contains {
            $0.activationPolicy == .regular && !$0.isTerminated
                && $0.bundleURL?.deletingPathExtension().lastPathComponent == target.name
        }
    }

    private static func requiresAppQuit(_ row: ReviewedProcess, _ target: ProcessReviewTarget) -> Bool {
        NSRunningApplication(processIdentifier: row.id.pid)?.activationPolicy == .regular || runningGUIGroup(target)
    }

    /// Use normal app quit (save dialogs still work), never a display-name-only lookup.
    static func guiApp(_ row: ReviewedProcess, _ target: ProcessReviewTarget) -> NSRunningApplication? {
        guard let app = NSRunningApplication(processIdentifier: row.id.pid),
              app.activationPolicy == .regular, !app.isTerminated,
              let launch = app.launchDate,
              abs(launch.timeIntervalSince1970 - Double(row.id.started)) < 1,
              target.pid != nil || app.bundleURL?.deletingPathExtension().lastPathComponent == target.name else { return nil }
        return app
    }

    private static func quitGUI(_ row: ReviewedProcess, _ target: ProcessReviewTarget) async -> Outcome {
        guard let app = guiApp(row, target), app.terminate() else {
            return .failed(String(localized: "macOS could not ask this app to quit."))
        }
        for _ in 0..<12 {
            if app.isTerminated { return .exited }
            try? await Task.sleep(for: .milliseconds(250))
            if Task.isCancelled { return .stillRunning }
        }
        return app.isTerminated ? .exited : .stillRunning
    }
}

/// The same Process Doctor diagnostics, narrowed to the Dashboard row that opened it.
struct ProcessReviewSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var model: ProcessReviewModel
    @State private var confirmation: ProcessReviewModel.Action?
    let didQuit: () -> Void

    init(target: ProcessReviewTarget, didQuit: @escaping () -> Void) {
        _model = State(initialValue: ProcessReviewModel(target: target))
        self.didQuit = didQuit
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Process Doctor").font(.app(19, weight: .semibold)).accessibilityAddTraits(.isHeader)
                    Text(verbatim: model.target.name).font(.app(15))
                }
                Spacer()
                if model.busy { ProgressView().controlSize(.small).accessibilityLabel(Text("Checking processes")) }
                Button("Refresh") { Task { await model.refresh() } }.disabled(model.busy)
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction).disabled(model.busy)
            }
            if let error = model.error {
                Label {
                    Text(verbatim: error).textSelection(.enabled)
                } icon: {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.dim)
                }
                .font(.app(13))
            }
            if let feedback = model.feedback { Text(verbatim: feedback).font(.app(13)) }
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if let before = model.before {
                        readingSection("Before quitting", before)
                        if let after = model.after {
                            readingSection("After quitting", after)
                            Text("These are short samples, not a guarantee of sustained improvement.")
                                .font(.app(12)).foregroundStyle(.secondary)
                        }
                    } else if let current = model.current {
                        readingSection("Current reading", current)
                    }

                    if model.target.metric == .memory, model.current != nil {
                        Text("Process memory is not the amount of RAM freed.")
                            .font(.app(12)).foregroundStyle(.secondary)
                    }
                    if model.current?.count == 0 {
                        Text("No matching process is currently available to quit.")
                            .foregroundStyle(.secondary)
                    }
                    if let count = model.current?.count, count > model.rows.count {
                        Text("Showing \(model.rows.count) of \(count) matching processes.")
                            .font(.app(12)).foregroundStyle(.secondary)
                    }
                    let guiIDs = Set(model.rows.lazy.filter { ProcessReviewModel.guiApp($0, model.target) != nil }.map(\.id))
                    let groupIsApp = ProcessReviewModel.runningGUIGroup(model.target)
                    if groupIsApp, guiIDs.isEmpty {
                        Text("Quit this app normally. Its process cannot be stopped here.")
                            .font(.app(12)).foregroundStyle(.secondary)
                    }
                    ForEach(model.rows) { row in
                        let isApp = guiIDs.contains(row.id)
                        let isRegular = NSRunningApplication(processIdentifier: row.id.pid)?.activationPolicy == .regular
                        processRow(row, isApp: isApp, offerQuit: isApp || (!isRegular && !groupIsApp))
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(22).frame(minWidth: 540, idealWidth: 620, minHeight: 360, idealHeight: 475)
        .cleanerPopupSurface()
        .interactiveDismissDisabled(model.busy)
        .task { await model.refresh() }
        .sheet(isPresented: Binding(get: { confirmation != nil }, set: { if !$0 { confirmation = nil } })) {
            if let action = confirmation {
                CleanerConfirmationSheet(
                    title: action.force ? String(localized: "Force quit process?") : String(localized: "Quit?"),
                    detail: String(localized: "\(action.process.name) (PID \(action.process.id.pid)). Save your work first. Unsaved changes could be lost."),
                    actionTitle: action.force ? String(localized: "Force Quit") : String(localized: "Quit"),
                    cancel: { confirmation = nil }
                ) {
                    confirmation = nil
                    Task { if await model.perform(action) { didQuit() } }
                }
            }
        }
    }

    private func readingSection(_ title: LocalizedStringKey, _ reading: ProcessReviewReading) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.app(14, weight: .semibold)).accessibilityAddTraits(.isHeader)
            Text("Matching processes: \(reading.count)")
            if model.target.metric == .cpu {
                Text("CPU (per core): \(reading.cpu.map { percent($0) } ?? "—")")
            } else {
                Text("Process memory: \(reading.memory.map { memBytes($0) } ?? "—")")
                Text("Mac memory pressure: \(reading.pressureLabel)")
            }
        }
        .font(.app(13))
    }

    private func processRow(_ row: ReviewedProcess, isApp: Bool, offerQuit: Bool) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text("\(row.name) (PID \(row.id.pid))").font(.app(14, weight: .medium))
                    Text(verbatim: "\(percent(row.cpu)) CPU · \(memBytes(row.memory))").font(.app(12)).foregroundStyle(.secondary)
                }
                Spacer()
                // For a GUI app, prefer closing the app over killing one of its helpers.
                if row.canQuit && offerQuit {
                    if model.forceCandidate?.id == row.id {
                        Button("Force Quit") { confirmation = .process(row, force: true) }
                            .accessibilityLabel(Text("Force quit \(row.name), PID \(row.id.pid)"))
                    } else {
                        Button(isApp ? String(localized: "Quit App") : String(localized: "Quit Process")) {
                            confirmation = isApp ? .application(row) : .process(row, force: false)
                        }
                        .accessibilityLabel(Text("Quit \(row.name), PID \(row.id.pid)"))
                    }
                }
            }
            if row.reasons.isEmpty {
                Text("High use alone does not mean this process is stuck.").font(.app(12)).foregroundStyle(.secondary)
            } else {
                Text(verbatim: row.reasons.map(HogsPage.reason).joined(separator: " · "))
                    .font(.app(12)).foregroundStyle(.secondary)
            }
        }
        .disabled(model.busy)
    }
}
