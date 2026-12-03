import SwiftUI
import UserNotifications

/// Settings › Permissions: what OpenCleaner may need from macOS, whether it has it, and a
/// button straight to the right pane of System Settings.
struct PermissionsSettings: View {
    @State private var fullDisk: Bool?
    @State private var notifications: Bool?

    var body: some View {
        Form {
            Section {
                row(icon: "externaldrive.badge.checkmark",
                    title: String(localized: "Full Disk Access"),
                    why: String(localized: "Measure and empty the Trash, clean Mail attachments and read which apps have privacy permissions."),
                    granted: fullDisk,
                    pane: "com.apple.preference.security?Privacy_AllFiles",
                    // macOS applies Full Disk Access to an app when it starts
                    reopen: fullDisk == false)
                row(icon: "app.badge.checkmark",
                    title: String(localized: "App Management"),
                    why: String(localized: "Uninstall apps and slim them. macOS asks the first time; allow it here if you declined."),
                    granted: nil,
                    pane: "com.apple.preference.security?Privacy_AppBundles")
                row(icon: "bell.badge",
                    title: String(localized: "Notifications"),
                    why: String(localized: "Report scheduled cleaning and warn when the disk is almost full."),
                    granted: notifications,
                    pane: "com.apple.Notifications-Settings.extension?id=\(Bundle.main.bundleIdentifier ?? "")")
            } footer: {
                Note("Not in the list? Click + under the list and choose OpenCleaner in Applications. After you change a permission, come back here: the status updates. Full Disk Access takes effect once OpenCleaner is reopened.")
            }
        }
        .formStyle(.grouped)
        .fixedSize(horizontal: false, vertical: true)
        .scrollIndicators(.hidden)
        .task { await refresh() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { await refresh() }
        }
    }

    private func row(icon: String, title: String, why: String, granted: Bool?, pane: String, reopen: Bool = false) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: icon).font(.title2).foregroundStyle(.secondary).frame(width: 28)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(verbatim: title).fontWeight(.medium)
                    status(granted)
                }
                Text(verbatim: why).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer()
            VStack(alignment: .trailing, spacing: 6) {
                Button(String(localized: "Open Settings")) {
                    if let url = URL(string: "x-apple.systempreferences:\(pane)") { NSWorkspace.shared.open(url) }
                }
                if reopen {
                    Button(String(localized: "Reopen OpenCleaner"), action: relaunchApp)
                        .help(String(localized: "Allowed already? macOS applies it when OpenCleaner starts again."))
                }
            }
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private func status(_ granted: Bool?) -> some View {
        switch granted {
        case true?: Label(String(localized: "Allowed"), systemImage: "checkmark.circle.fill").foregroundStyle(.green)
        case false?: Label(String(localized: "Not allowed"), systemImage: "exclamationmark.circle.fill").foregroundStyle(.orange)
        case nil: Label(String(localized: "Asked when needed"), systemImage: "questionmark.circle").foregroundStyle(.secondary)
        }
    }

    private func refresh() async {
        fullDisk = Self.hasFullDiskAccess()
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        notifications = switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral: true
        case .denied: false
        default: nil  // not asked yet: asked the first time something is reported
        }
    }

    /// Full Disk Access is on when a folder macOS protects can be listed. The user TCC
    /// database used to serve as the probe, but newer macOS no longer has that file.
    static func hasFullDiskAccess() -> Bool {
        let home = FileManager.default.homeDirectoryForCurrentUser
        let probes = ["Library/Safari", "Library/Mail", "Library/Messages", "Library/Suggestions",
                      "Library/Cookies", "Library/HomeKit"].map { home.appendingPathComponent($0) }
            + [URL(fileURLWithPath: "/Library/Application Support/com.apple.TCC")]
        if probes.contains(where: { (try? FileManager.default.contentsOfDirectory(atPath: $0.path)) != nil }) {
            return true
        }
        let tcc = home.appendingPathComponent("Library/Application Support/com.apple.TCC/TCC.db")
        guard let handle = try? FileHandle(forReadingFrom: tcc) else { return false }
        try? handle.close()
        return true
    }
}
