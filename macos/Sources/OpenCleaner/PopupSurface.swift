import SwiftUI

extension EnvironmentValues {
    @Entry var popupPalette: [Color] = [Color(hex: "#3A3FB8"), Color(hex: "#1B1446")]
}

struct CleanerPopupSurface: ViewModifier {
    @Environment(\.popupPalette) private var palette

    func body(content: Content) -> some View {
        content
            .foregroundStyle(.white)
            .tint(.white)
            .environment(\.colorScheme, .dark)
            .background {
                LinearGradient(colors: palette.paddedPalette, startPoint: .topLeading, endPoint: .bottomTrailing)
                    // Preserve the module hue while keeping white controls legible.
                    .overlay(Color.black.opacity(0.50))
                    .ignoresSafeArea()
            }
    }
}

/// Compact app-owned confirmation. No default destructive action or repeated file list.
struct CleanerConfirmationSheet: View {
    let title: String
    var detail: String?
    let actionTitle: String
    var destructive = true
    var current = true
    var canConfirm = true
    let cancel: () -> Void
    let confirm: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(verbatim: title).font(.title3.bold()).accessibilityAddTraits(.isHeader)
                .fixedSize(horizontal: false, vertical: true)
            if let detail {
                Text(verbatim: detail).font(.callout).foregroundStyle(.dim)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !current {
                Text("The scan or selection changed. Close this review and check again.").foregroundStyle(.dim)
            }
            HStack {
                Spacer()
                Button(String(localized: "Cancel"), action: cancel).keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier("confirmation-cancel")
                Button(actionTitle, role: destructive ? .destructive : nil) {
                    if current && canConfirm { confirm() }
                }
                .disabled(!current || !canConfirm)
                .accessibilityIdentifier("confirmation-commit")
            }
            .buttonStyle(.bordered)
            .padding(.top, 4)
        }
        .padding(20)
        .frame(width: 490)
        .cleanerPopupSurface()
        .presentationSizing(.fitted)
    }
}

extension View {
    func cleanerConfirmation(_ title: String, detail: String? = nil, isPresented: Binding<Bool>,
                             actionTitle: String, destructive: Bool = true,
                             action: @escaping () -> Void) -> some View {
        sheet(isPresented: isPresented) {
            CleanerConfirmationSheet(title: title, detail: detail, actionTitle: actionTitle, destructive: destructive,
                                     cancel: { isPresented.wrappedValue = false }) {
                // Read the requested target before clearing the presenting binding.
                action()
                isPresented.wrappedValue = false
            }
        }
    }
}
