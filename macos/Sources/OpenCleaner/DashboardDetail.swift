import Charts
import SwiftUI

// MARK: history

/// The last 60 readings of what the dashboard charts. A reading that lacks a field (older
/// engine, no GPU, no battery) adds nothing to that series. Appending is a handful of array
/// pushes once per refresh; nothing is recomputed while drawing.
struct StatusHistory {
    enum Series: CaseIterable { case cpu, memory, swap, down, up, read, write, gpu }
    static let capacity = 60
    private var store: [Series: [Double]] = [:]

    subscript(series: Series) -> [Double] { store[series] ?? [] }

    mutating func append(_ status: JSON) {
        let disk = DashboardPage.rootDisk(status)
        let readings: [(Series, Double?)] = [
            (.cpu, status.cpu.usage.double), (.memory, status.memory.used_percent.double),
            (.swap, status.memory.swap_used.double), (.down, status.network.down_bps.double),
            (.up, status.network.up_bps.double), (.read, disk.read_bps.double),
            (.write, disk.write_bps.double), (.gpu, status.gpu.double),
        ]
        for (series, value) in readings {
            guard let value else { continue }
            store[series, default: []].append(value)
            if store[series]!.count > Self.capacity { store[series]!.removeFirst() }
        }
    }
}

/// Axes-free trend line for a tile. Hidden until there are two readings to join.
struct Sparkline: View {
    let values: [Double]
    /// fixed top of the scale (100 for percentages); nil fits the data
    var max: Double?

    var body: some View {
        if values.count >= 2 {
            Chart {
                ForEach(Array(values.enumerated()), id: \.offset) { i, v in
                    AreaMark(x: .value("t", i), y: .value("v", v))
                        .foregroundStyle(.linearGradient(colors: [Color.warn.opacity(0.35), .clear], startPoint: .top, endPoint: .bottom))
                    LineMark(x: .value("t", i), y: .value("v", v)).foregroundStyle(Color.warn)
                }
            }
            .chartXAxis(.hidden).chartYAxis(.hidden)
            .chartXScale(domain: 0...Swift.max(1, values.count - 1))
            .chartYScale(domain: 0...(max ?? Swift.max(values.max() ?? 1, 1)))
            .frame(height: 28)
            .accessibilityHidden(true)
        }
    }
}

/// Labelled history chart for a detail page; hidden until a line has two readings.
struct HistoryChart: View {
    struct Line: Identifiable {
        let name: String
        let values: [Double]
        let color: Color
        var id: String { name }
    }
    let title: String
    let lines: [Line]
    var max: Double?
    let format: (Double) -> String

    var body: some View {
        if lines.contains(where: { $0.values.count >= 2 }) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 14) {
                    Text(verbatim: title).font(.app(15, weight: .semibold))
                    Spacer()
                    if lines.count > 1 {
                        ForEach(lines) { line in
                            HStack(spacing: 5) {
                                Circle().fill(line.color).frame(width: 8, height: 8).accessibilityHidden(true)
                                Text(verbatim: line.name).font(.app(12)).foregroundStyle(.dim)
                            }
                        }
                    }
                }
                Chart {
                    ForEach(lines) { line in
                        ForEach(Array(line.values.enumerated()), id: \.offset) { i, v in
                            LineMark(x: .value("t", i), y: .value(line.name, v), series: .value("series", line.name))
                                .foregroundStyle(by: .value("series", line.name))
                        }
                    }
                }
                .chartForegroundStyleScale(domain: lines.map(\.name), range: lines.map(\.color))
                .chartLegend(.hidden)
                .chartXAxis(.hidden)
                .chartXScale(domain: 0...Swift.max(1, (lines.map(\.values.count).max() ?? 0) - 1))
                .chartYScale(domain: 0...(max ?? Swift.max(lines.flatMap(\.values).max() ?? 1, 1)))
                .chartYAxis {
                    AxisMarks(position: .leading) { v in
                        AxisGridLine().foregroundStyle(.white.opacity(0.1))
                        AxisValueLabel { if let d = v.as(Double.self) { Text(verbatim: format(d)).font(.app(11)).foregroundStyle(.dim) } }
                    }
                }
                .frame(height: 120)
            }
            .padding(20).frame(maxWidth: .infinity, alignment: .leading).glassPanel()
        }
    }
}

// MARK: health

extension DashboardPage {
    struct Health: Equatable {
        enum Level: Int { case loading, unavailable, incomplete, stale, good, attention, critical }
        var level: Level
        var reason: String
        /// where the reason is explained; nil when all is well
        var target: Kind?
    }

    /// The root volume, else the first one (the contract says disks[0]).
    static func rootDisk(_ s: JSON) -> JSON {
        s.disks.array.first { $0.mount.string == "/" } ?? s.disks.array.first ?? JSON(nil)
    }

    static func swapFraction(_ m: JSON) -> Double? {
        guard let total = m.swap_total.double, total.isFinite, total > 0, let used = m.swap_used.double,
              used.isFinite, (0...total).contains(used) else { return nil }
        return used / total
    }

    /// Longer than any automatic refresh interval. Older values are still visible with their timestamp.
    static let healthFreshFor: TimeInterval = 60

    static func displayHealth(status: JSON, thermal: ProcessInfo.ThermalState, updatedAt: Date?,
                              loading: Bool, failed: Bool, now: Date) -> Health {
        if updatedAt == nil {
            if failed && !loading {
                return .init(level: .unavailable, reason: String(localized: "Refresh to try reading system status again."))
            }
            return .init(level: .loading, reason: String(localized: "Waiting for the first system reading."))
        }
        if loading {
            return .init(level: .stale, reason: String(localized: "Refreshing. The figures shown are from the previous reading."))
        }
        if failed {
            return .init(level: .stale, reason: String(localized: "The last refresh failed. The figures shown are from the previous reading."))
        }
        if let updatedAt, now.timeIntervalSince(updatedAt) >= healthFreshFor {
            return .init(level: .stale, reason: String(localized: "Refresh for current figures."))
        }
        return health(status: status, thermal: thermal)
    }

    /// One word from memory pressure, swap, free disk and heat; the worst known problem is the reason.
    static func health(status s: JSON, thermal: ProcessInfo.ThermalState) -> Health {
        var found: [Health] = []
        func add(_ level: Health.Level, _ reason: String, _ target: Kind) { found.append(.init(level: level, reason: reason, target: target)) }
        switch s.memory.pressure.string {
        case "critical": add(.critical, String(localized: "Memory pressure is critical"), .memory)
        case "warning": add(.attention, String(localized: "Memory pressure is high"), .memory)
        default: break
        }
        if let swap = swapFraction(s.memory) {
            if swap > 0.9 { add(.critical, String(localized: "Swap is almost full"), .memory) }
            else if swap > 0.8 { add(.attention, String(localized: "Swap is more than 80% used"), .memory) }
        }
        let disk = rootDisk(s)
        let diskKnown = disk.total.double.map { total in
            total.isFinite && total > 0 && (disk.used.double.map { $0.isFinite && (0...total).contains($0) } ?? false)
        } ?? false
        if diskKnown, let total = disk.total.double, let used = disk.used.double {
            let free = (total - used) / total
            if free < 0.05 { add(.critical, String(localized: "The disk is almost full"), .disk) }
            else if free < 0.1 { add(.attention, String(localized: "Less than 10% of the disk is free"), .disk) }
        }
        switch thermal {
        case .critical: add(.critical, String(localized: "The Mac is overheating"), .cpu)
        case .serious: add(.attention, String(localized: "The Mac is running hot"), .cpu)
        default: break
        }
        // the worst first; stable among equals, so memory comes before disk before heat
        if let worst = found.max(by: { $0.level.rawValue < $1.level.rawValue }) { return worst }
        // Zero swap is a valid reading on an idle Mac; missing counters or pressure are not.
        let swapKnown = s.memory.swap_total.double.map { total in
            total.isFinite && total >= 0 && (s.memory.swap_used.double.map { $0.isFinite && (0...total).contains($0) } ?? false)
        } ?? false
        guard s.memory.pressure.string == "normal", swapKnown, diskKnown, thermal == .nominal || thermal == .fair else {
            return .init(level: .incomplete, reason: String(localized: "Some health readings are unavailable."))
        }
        return .init(level: .good, reason: String(localized: "Memory, disk and temperature look fine"))
    }

    func healthLine(_ h: Health) -> some View {
        let color = switch h.level {
        case .loading, .unavailable, .incomplete, .stale: Color.secondary
        case .good: Color(hex: "#66BB6A")
        case .attention: Color.warn
        case .critical: Color(hex: "#EF5350")
        }
        let word = switch h.level {
        case .loading: String(localized: "Reading system status")
        case .unavailable: String(localized: "Status unavailable")
        case .incomplete: String(localized: "Partial reading")
        case .stale: String(localized: "Previous reading")
        case .good: String(localized: "Good")
        case .attention: String(localized: "Needs attention")
        case .critical: String(localized: "Critical")
        }
        let row = HStack(spacing: 8) {
                Circle().fill(color).frame(width: 10, height: 10).accessibilityHidden(true)
                Text(verbatim: word).font(.app(15, weight: .semibold))
                Text(verbatim: "· \(h.reason)").foregroundStyle(.dim)
                if h.target != nil { Image(systemName: "chevron.right").foregroundStyle(.dim) }
            }
            .font(.app(13))
            .contentShape(Rectangle())
        // a plain line when there is nothing to open (VoiceOver would read a dimmed button)
        return Group {
            if let t = h.target {
                Button { detail = t } label: { row }.buttonStyle(.plain)
            } else {
                row.accessibilityElement(children: .combine)
            }
        }
        .padding(.top, -6)
    }
}

// MARK: detail pages

extension DashboardPage {
    /// "P1", "E2" when the engine knows the core kind, else "Core N".
    static func coreLabels(_ cores: [JSON]) -> [String] {
        var seen: [String: Int] = [:]
        return cores.enumerated().map { i, c in
            if let kind = c.kind.string, let letter = ["performance": "P", "efficiency": "E"][kind] {
                seen[kind, default: 0] += 1
                return "\(letter)\(seen[kind]!)"
            }
            return String(localized: "Core \(i + 1)")
        }
    }

    /// Swap-outs per second from which the Mac is really short of memory (each is a page
    /// written to disk); a few per second is ordinary housekeeping.
    static let heavySwapOutsPerSecond = 50.0

    static func swapActivity(_ m: JSON) -> String? {
        guard let out = m.swapouts_per_s.double else { return nil }
        if out >= heavySwapOutsPerSecond { return String(localized: "Swapping heavily") }
        if out >= 1 || (m.swapins_per_s.double ?? 0) >= 1 { return String(localized: "Swapping lightly") }
        return String(localized: "Not swapping")
    }

    static func thermalWord(_ t: ProcessInfo.ThermalState) -> String {
        switch t {
        case .nominal: String(localized: "Normal")
        case .fair: String(localized: "Fair")
        case .serious: String(localized: "Serious")
        default: String(localized: "Critical")
        }
    }

    private static func perSecond(_ n: Double?) -> String { n.map { "\(bytes($0))/s" } ?? "—" }
    private static func pages(_ n: Double?) -> String? { n.map { "\(Int($0.rounded())) / s" } }

    /// The card's headline under the title, so the page says where things stand at a glance.
    static func summary(_ kind: Kind, _ s: JSON) -> String {
        let disk = rootDisk(s)
        let parts: [String?] = switch kind {
        case .cpu: [percent(s.cpu.usage.double), load(s.cpu)]
        case .memory: [percent(s.memory.used_percent.double), "\(memBytes(s.memory.used.double)) / \(memBytes(s.memory.total.double))"]
        case .disk: [percent(disk.used_percent.double), String(localized: "\(bytes(disk.total.double.flatMap { t in disk.used.double.map { t - $0 } })) free")]
        case .trash: [s.trash_size.double.map { $0 == 0 ? String(localized: "Empty") : bytes($0) }]
        }
        return parts.compactMap { $0 }.joined(separator: " · ")
    }

    static func symbol(_ kind: Kind) -> String {
        switch kind {
        case .cpu: "cpu"
        case .memory: "memorychip"
        case .disk: "internaldrive"
        case .trash: "trash"
        }
    }

    static func title(_ kind: Kind) -> String {
        switch kind {
        case .cpu: String(localized: "CPU")
        case .memory: String(localized: "Memory")
        case .disk: String(localized: "Disk")
        case .trash: String(localized: "Trash")
        }
    }

    func detailPage(_ kind: Kind) -> some View {
        let s = stream.snapshot
        return ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                PageHeader(art: "dashboard", symbol: Self.symbol(kind), title: Self.title(kind), status: Self.summary(kind, s)) {
                    // the same Back button as Space Lens
                    Button { detail = nil } label: { Label(String(localized: "Back"), systemImage: "chevron.left").labelStyle(.iconOnly) }
                        .buttonStyle(.pill)
                        .help(String(localized: "Back"))
                        .keyboardShortcut("[", modifiers: .command)
                }
                switch kind {
                case .cpu: cpuPage(s)
                case .memory: memoryPage(s)
                case .disk: diskPage(s)
                case .trash:
                    detailPanel(String(localized: "Details"), [(String(localized: "Size"), s.trash_size.double.map { $0 == 0 ? String(localized: "Empty") : bytes($0) } ?? "—")])
                    Button(String(localized: "Open Trash"), action: openTrash).buttonStyle(.pill)
                }
            }
            .padding(.horizontal, Layout.side).padding(.bottom, 32)
        }
        .scrollIndicators(.never)
    }

    // MARK: CPU

    @ViewBuilder private func cpuPage(_ s: JSON) -> some View {
        let rows: [(String, String)] = {
            var rows = Self.cpuRows(s.cpu)
            if let g = s.gpu.double { rows.append((String(localized: "GPU"), percent(g))) }
            rows.append((String(localized: "Thermal state"), Self.thermalWord(ProcessInfo.processInfo.thermalState)))
            return rows
        }()
        detailPanel(String(localized: "Details"), rows)
        let cores = s.cpu.per_core.array
        if !cores.isEmpty {
            let labels = Self.coreLabels(cores)
            VStack(alignment: .leading, spacing: 8) {
                Text("Usage per core").font(.app(15, weight: .semibold)).padding(.bottom, 2)
                ForEach(Array(cores.enumerated()), id: \.offset) { i, c in
                    HStack(spacing: 12) {
                        Text(verbatim: labels[i]).frame(width: 64, alignment: .leading)
                        UsageBar(fraction: (c.usage.double ?? 0) / 100)
                        Text(verbatim: percent(c.usage.double)).monospacedDigit().foregroundStyle(.dim).frame(width: 44, alignment: .trailing)
                    }
                    .font(.app(13))
                }
            }
            .padding(20).frame(maxWidth: .infinity, alignment: .leading).glassPanel()
        }
        HistoryChart(title: String(localized: "Usage over the last readings"), lines: [
            .init(name: String(localized: "CPU"), values: stream.history[.cpu], color: .warn),
            .init(name: String(localized: "GPU"), values: stream.history[.gpu], color: Color(hex: "#4FC3F7")),
        ].filter { !$0.values.isEmpty }, max: 100, format: { percent($0) })
        appsPanel(String(localized: "Top apps by CPU"),
                  s.top_apps_cpu.array.isEmpty ? s.top_processes.array : s.top_apps_cpu.array,
                  metric: .cpu, grouped: !s.top_apps_cpu.array.isEmpty)
    }

    // MARK: memory

    @ViewBuilder private func memoryPage(_ s: JSON) -> some View {
        let m = s.memory
        compositionPanel(m)
        let rows: [(String, String)] = {
            var rows = Self.memoryStateRows(m)
            if let w = Self.swapActivity(m) { rows.append((String(localized: "Swap activity"), w)) }
            if let i = Self.pages(m.swapins_per_s.double), let o = Self.pages(m.swapouts_per_s.double) {
                rows.append((String(localized: "Swap in / out (pages)"), "\(i) · \(o)"))
            }
            if let i = Self.pages(m.pageins_per_s.double), let o = Self.pages(m.pageouts_per_s.double) {
                rows.append((String(localized: "Page in / out (pages)"), "\(i) · \(o)"))
            }
            if let r = m.compression_ratio.double {
                rows.append((String(localized: "Compression ratio"), "\(r.formatted(.number.precision(.fractionLength(1)))) : 1"))
            }
            return rows
        }()
        detailPanel(String(localized: "Details"), rows)
        HistoryChart(title: String(localized: "Memory in use"), lines: [.init(name: String(localized: "Memory"), values: stream.history[.memory], color: .warn)],
                     max: 100, format: { percent($0) })
        HistoryChart(title: String(localized: "Swap used"), lines: [.init(name: String(localized: "Swap"), values: stream.history[.swap], color: Color(hex: "#FF8A65"))],
                     format: { memBytes($0) })
        appsPanel(String(localized: "Top apps by memory"),
                  s.top_apps.array.isEmpty ? s.top_memory.array : s.top_apps.array.sorted { ($0.memory_bytes.double ?? 0) > ($1.memory_bytes.double ?? 0) },
                  metric: .memory, grouped: !s.top_apps.array.isEmpty)
    }

    /// app / wired / compressed / cached / free as one stacked bar with its legend.
    @ViewBuilder private func compositionPanel(_ m: JSON) -> some View {
        let parts: [(String, Double?, Color)] = [
            (String(localized: "App memory"), m.app.double, Color(hex: "#FFD54F")),
            (String(localized: "Wired"), m.wired.double, Color(hex: "#FF8A65")),
            (String(localized: "Compressed"), m.compressed.double, Color(hex: "#BA68C8")),
            (String(localized: "Cached files"), m.cached.double, Color(hex: "#4FC3F7")),
        ]
        let known = parts.compactMap { p in p.1.map { (p.0, $0, p.2) } }
        if let total = m.total.double, total > 0, !known.isEmpty {
            let free = max(total - known.reduce(0) { $0 + $1.1 }, 0)
            let segments = known + [(String(localized: "Free"), free, Color.white.opacity(0.2))]
            VStack(alignment: .leading, spacing: 12) {
                Text("Memory composition").font(.app(15, weight: .semibold))
                GeometryReader { g in
                    HStack(spacing: 1) {
                        ForEach(Array(segments.enumerated()), id: \.offset) { _, seg in
                            Rectangle().fill(seg.2).frame(width: max(g.size.width * seg.1 / total, 0))
                        }
                    }
                }
                .frame(height: 14).clipShape(Capsule())
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 150), alignment: .leading)], alignment: .leading, spacing: 6) {
                    ForEach(Array(segments.enumerated()), id: \.offset) { _, seg in
                        HStack(spacing: 6) {
                            Circle().fill(seg.2).frame(width: 8, height: 8).accessibilityHidden(true)
                            Text(verbatim: seg.0)
                            Text(verbatim: memBytes(seg.1)).monospacedDigit().foregroundStyle(.dim)
                        }
                        .font(.app(13))
                    }
                }
            }
            .padding(20).frame(maxWidth: .infinity, alignment: .leading).glassPanel()
        }
    }

    // MARK: disk, network, battery

    @ViewBuilder private func diskPage(_ s: JSON) -> some View {
        let disk = Self.rootDisk(s)
        let snapshots = disk.snapshots.double.map { Int($0) }
        let free = disk.total.double.flatMap { t in disk.used.double.map { t - $0 } }
        let rows: [(String, String)] = {
            var rows = [
            (String(localized: "Total"), bytes(disk.total.double)),
            (String(localized: "Used"), "\(bytes(disk.used.double)) (\(percent(disk.used_percent.double)))"),
            (String(localized: "Free"), bytes(free)),
        ]
            if let p = disk.purgeable.double { rows.append((String(localized: "Purgeable"), bytes(p))) }
            if disk.read_bps.double != nil { rows.append((String(localized: "Read"), Self.perSecond(disk.read_bps.double))) }
            if disk.write_bps.double != nil { rows.append((String(localized: "Write"), Self.perSecond(disk.write_bps.double))) }
            if let smart = disk.smart.string { rows.append((String(localized: "SMART status"), smart)) }
            if let n = snapshots { rows.append((String(localized: "Local snapshots"), "\(n)")) }
            return rows
        }()
        detailPanel(String(localized: "Details"), rows)
        // the notes explain the rows just above them
        if disk.purgeable.double != nil {
            Text("Purgeable space is counted as available by macOS and is freed automatically when needed, so it is not added to Free above.")
                .font(.app(12)).foregroundStyle(.dim)
        }
        if let n = snapshots, n > 0 {
            // there is no tool for Time Machine snapshots: say plainly what the app can and cannot do
            Text("Local Time Machine snapshots are kept by macOS, and OpenCleaner cannot delete them. macOS removes them by itself after about a day, or sooner when the disk runs low. The number shown is a count, not a size, and Space Lens does not list their space.")
                .font(.app(12)).foregroundStyle(.dim)
        }
        HistoryChart(title: String(localized: "Disk throughput"), lines: [
            .init(name: String(localized: "Read"), values: stream.history[.read], color: Color(hex: "#4FC3F7")),
            .init(name: String(localized: "Write"), values: stream.history[.write], color: .warn),
        ].filter { !$0.values.isEmpty }, format: { "\(bytes($0))/s" })
        HStack {
            Button(String(localized: "Open Space Lens")) { Automation.shared.openModule = .spaceLens }.buttonStyle(.pill)
            Button(String(localized: "Clean junk")) { Automation.shared.openModule = .tool("clean") }.buttonStyle(.pill)
        }
        networkPanel(s.network)
        batteryPanel(s.battery)
    }

    @ViewBuilder private func networkPanel(_ n: JSON) -> some View {
        if n.down_bps.double != nil || n.up_bps.double != nil {
            let rows: [(String, String)] = {
                var rows = [
                (String(localized: "Download"), Self.perSecond(n.down_bps.double)),
                (String(localized: "Upload"), Self.perSecond(n.up_bps.double)),
            ]
                if let d = n.total_down.double { rows.append((String(localized: "Total downloaded"), bytes(d))) }
                if let u = n.total_up.double { rows.append((String(localized: "Total uploaded"), bytes(u))) }
                return rows
            }()
            detailPanel(String(localized: "Network"), rows)
            Text("Totals add up every active network interface. With a VPN, tunnel or bridge running, the same traffic can be counted twice, so these figures may read higher than your real internet speed. Totals count since the Mac started.")
                .font(.app(12)).foregroundStyle(.dim)
            HistoryChart(title: String(localized: "Network throughput"), lines: [
                .init(name: String(localized: "Download"), values: stream.history[.down], color: Color(hex: "#4FC3F7")),
                .init(name: String(localized: "Upload"), values: stream.history[.up], color: .warn),
            ].filter { !$0.values.isEmpty }, format: { "\(bytes($0))/s" })
        }
    }

    @ViewBuilder private func batteryPanel(_ b: JSON) -> some View {
        if let pct = b.percent.double {
            let rows: [(String, String)] = {
                var rows = [
                (String(localized: "Charge"), percent(pct)),
                (String(localized: "Power source"), b.charging.bool ? String(localized: "Charging") : String(localized: "On battery")),
            ]
                if let c = b.cycles.double { rows.append((String(localized: "Cycles"), "\(Int(c))")) }
                if let h = b.health_percent.double { rows.append((String(localized: "Health"), percent(h))) }
                if let w = b.power_w.double { rows.append((String(localized: "Power"), "\(w.formatted(.number.precision(.fractionLength(1)))) W")) }
                if let m = b.minutes_remaining.double, m > 0 { rows.append((String(localized: "Time remaining"), duration(m * 60))) }
                return rows
            }()
            detailPanel(String(localized: "Battery"), rows)
        }
    }

    @ViewBuilder func appsPanel(_ title: String, _ apps: [JSON], metric: ProcessReviewTarget.Metric, grouped: Bool, limit: Int = 8) -> some View {
        if !apps.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                Text(verbatim: title).font(.app(15, weight: .semibold))
                ForEach(Array(apps.prefix(limit).enumerated()), id: \.offset) { _, p in
                    HStack {
                        let n = Int(p.processes.double ?? 1)
                        Text(verbatim: (p.name.string ?? "?") + (n > 1 ? " ×\(n)" : "")).lineLimit(1)
                        Spacer()
                        Text(verbatim: "\(percent(p.cpu.double)) CPU · \(memBytes(p.memory_bytes.double))").monospacedDigit().foregroundStyle(.dim)
                        if let target = ProcessReviewTarget(row: p, metric: metric, grouped: grouped) {
                            Button("Review") { processReview = target }
                                .buttonStyle(.pill)
                                .accessibilityLabel(Text("Review \(target.name) in Process Doctor"))
                        }
                    }
                    .font(.app(13))
                }
            }
            .padding(20).frame(maxWidth: .infinity, alignment: .leading).glassPanel()
        }
    }
}
