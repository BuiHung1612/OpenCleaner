import SwiftUI
import UserNotifications

/// Settings › Permissions: what OpenCleaner may need from macOS, whether it has it, and a
/// button straight to the right pane of System Settings.
struct PermissionsSettings: View {
    @State private var notifications: Bool?
    var readNotifications: @MainActor () async -> Bool? = Self.systemNotificationStatus

    var body: some View {
        Form {
            Section {
                row(icon: "externaldrive.badge.checkmark",
                    title: String(localized: "Full Disk Access"),
                    why: String(localized: "Access protected data such as Mail and Trash. File ownership, macOS protections, and volume permissions still apply."),
                    granted: nil,
                    pane: "com.apple.preference.security?Privacy_AllFiles",
                    reopen: true,
                    checkInSettings: true)
            } footer: {
                Note("Missing from Full Disk Access? Click + and select the copy of OpenCleaner you use. After allowing access, quit and reopen that copy.")
            }
            Section {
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

    private func row(icon: String, title: String, why: String, granted: Bool?, pane: String, reopen: Bool = false, checkInSettings: Bool = false) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: icon).font(.title2).foregroundStyle(.secondary).frame(width: 28)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(verbatim: title).fontWeight(.medium)
                    if checkInSettings {
                        Label(String(localized: "Verify in System Settings"), systemImage: "questionmark.circle")
                            .foregroundStyle(.secondary)
                    } else {
                        status(granted)
                    }
                }
                Text(verbatim: why).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer()
            VStack(alignment: .trailing, spacing: 6) {
                Button(String(localized: "Open Settings")) {
                    if let url = URL(string: "x-apple.systempreferences:\(pane)") { NSWorkspace.shared.open(url) }
                }
                .accessibilityLabel(String(localized: "Open settings for \(title)"))
                if reopen {
                    Button(String(localized: "Reopen OpenCleaner"), action: relaunchApp)
                        .accessibilityLabel(String(localized: "Reopen OpenCleaner after granting Full Disk Access"))
                        .help(String(localized: "Allowed already? macOS applies it when OpenCleaner starts again."))
                }
            }
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .contain)
    }

    @ViewBuilder private func status(_ granted: Bool?) -> some View {
        switch granted {
        case true?: Label(String(localized: "Allowed"), systemImage: "checkmark.circle.fill").foregroundStyle(.green)
        case false?: Label(String(localized: "Not allowed"), systemImage: "exclamationmark.circle.fill").foregroundStyle(.orange)
        case nil: Label(String(localized: "Asked when needed"), systemImage: "questionmark.circle").foregroundStyle(.secondary)
        }
    }

    private func refresh() async { notifications = await readNotifications() }

    @MainActor private static func systemNotificationStatus() async -> Bool? {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        return switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral: true
        case .denied: false
        default: nil  // not asked yet: asked the first time something is reported
        }
    }

}

/// A scoped Settings suggestion from the failed operation, not a claimed TCC grant.
enum MacPermissionArea: String, CaseIterable, Identifiable {
    case filesAndFolders = "files_and_folders"
    case fullDiskAccess = "full_disk_access"
    case appManagement = "app_management"

    var id: String { rawValue }

    init?(_ hint: JSON) {
        guard let area = hint.area.string else { return nil }
        self.init(rawValue: area)
    }

    static func list(_ hints: JSON) -> [Self] {
        let areas = Set(hints.array.compactMap(Self.init))
        return allCases.filter(areas.contains)
    }

    var title: String {
        switch self {
        case .filesAndFolders: String(localized: "Check Files & Folders")
        case .fullDiskAccess: String(localized: "Check Full Disk Access")
        case .appManagement: String(localized: "Check App Management")
        }
    }

    var pane: String {
        switch self {
        case .filesAndFolders: "Privacy_FilesAndFolders"
        case .fullDiskAccess: "Privacy_AllFiles"
        case .appManagement: "Privacy_AppBundles"
        }
    }
}

struct MacPermissionButton: View {
    let area: MacPermissionArea
    var native = false

    @ViewBuilder var body: some View {
        if native { button.buttonStyle(.bordered) } else { button.buttonStyle(.pill) }
    }

    private var button: some View {
        Button(area.title) {
            // macOS, not OpenCleaner, presents and applies the authorization.
            if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(area.pane)") {
                NSWorkspace.shared.open(url)
            }
        }
    }
}
