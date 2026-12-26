import SwiftUI
import UIKit
#if canImport(NNRemoteIOSCore)
import NNRemoteIOSCore
#endif

public struct NNRemoteIOSRootView: View {
    @StateObject private var model = IOSAppModel()

    public init() {}

    public var body: some View {
        Group {
            if model.connected {
                RemoteSessionView(model: model)
            } else {
                ConnectionView(model: model)
            }
        }
        .tint(.blue)
    }
}

private struct ConnectionView: View {
    @ObservedObject var model: IOSAppModel
    @State private var settingsPresented = false
    @FocusState private var codeFocused: Bool
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.colorScheme) private var scheme

    private var i18n: NNIOSI18n { model.i18n }
    private var hasCode: Bool { !model.ticketInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        NavigationStack {
            GeometryReader { proxy in
                let short = proxy.size.height < 440
                let split = proxy.size.width >= 760 && !model.knownHosts.isEmpty && !typeSize.isAccessibilitySize
                ScrollView {
                    let layout = split
                        ? AnyLayout(HStackLayout(alignment: .top, spacing: 20))
                        : AnyLayout(VStackLayout(spacing: 22))
                    layout {
                        pairingPanel(short: short)
                        if !model.knownHosts.isEmpty { savedComputers }
                    }
                    .frame(maxWidth: split ? 940 : 460)
                    .padding(.horizontal, 20)
                    .padding(.vertical, short ? 8 : 20)
                    .frame(maxWidth: .infinity, minHeight: max(0, proxy.size.height),
                           alignment: model.knownHosts.isEmpty || split ? .center : .top)
                }
                .scrollDismissesKeyboard(.interactively)
                .scrollBounceBehavior(.basedOnSize)
                .background {
                    Color(uiColor: .systemGroupedBackground)
                        .ignoresSafeArea()
                        .onTapGesture { codeFocused = false }
                }
            }
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .principal) {
                    HStack(spacing: 7) {
                        if let logo = UIImage(named: "BrandMark") {
                            Image(uiImage: logo).resizable().frame(width: 24, height: 24)
                                .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .accessibilityHidden(true)
                        }
                        if let wm = UIImage(named: "BrandWordmark") {
                            Image(uiImage: wm)
                                .resizable()
                                .interpolation(.high)
                                .scaledToFit()
                                .frame(height: 17)
                                .accessibilityLabel("NNRemote")
                        } else {
                            Text("NNRemote").font(.headline)
                        }
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button(i18n.t("btn.settings"), systemImage: "gearshape") {
                        codeFocused = false
                        settingsPresented = true
                    }
                    .disabled(model.connecting)
                    .accessibilityIdentifier("settings")
                }
            }
        }
        .sheet(isPresented: $settingsPresented) {
            MobileSettings(model: model)
        }
        .sheet(isPresented: $model.showScanner) {
            QRCodeScannerView(onScanned: { code in
                model.showScanner = false
                model.ticketInput = code
                model.connectWithTicket()
            }, onCancel: {
                model.showScanner = false
            }, cancelTitle: i18n.t("btn.cancel"), hint: i18n.t("scan.hint"),
               unavailable: i18n.t("status.no_camera"))
            .ignoresSafeArea()
        }
    }

    private func pairingPanel(short: Bool) -> some View {
        VStack(spacing: 0) {
            if !short && model.knownHosts.isEmpty && !codeFocused && !typeSize.isAccessibilitySize {
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 30, weight: .medium))
                    .foregroundStyle(.primary.opacity(0.76))
                    .frame(width: 74, height: 74)
                    .background(Color(uiColor: .tertiarySystemGroupedBackground).opacity(0.45),
                                in: RoundedRectangle(cornerRadius: 21, style: .continuous))
                    .overlay(alignment: .bottomTrailing) {
                        Image(systemName: "qrcode.viewfinder")
                            .font(.system(size: 16, weight: .semibold)).foregroundStyle(.white)
                            .frame(width: 30, height: 30)
                            .background(.blue, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            .offset(x: 3, y: 3)
                    }
                    .accessibilityHidden(true)
                    .padding(.bottom, 20)
            }
            Text(i18n.t("home.title"))
                .font(.title2.weight(.semibold))
                .accessibilityAddTraits(.isHeader)
            if !short && model.knownHosts.isEmpty && !codeFocused {
                Text(i18n.t("home.hint"))
                    .foregroundStyle(.secondary).font(.subheadline)
                    .padding(.top, 7)
            }
            if model.connecting {
                HStack(spacing: 10) {
                    ProgressView()
                    Text(i18n.t("status.connecting"))
                }
                .padding(.vertical, 30)
                Button(i18n.t("btn.cancel")) { model.disconnect() }
                    .buttonStyle(.bordered).controlSize(.large)
            } else {
                Button {
                    codeFocused = false
                    model.alertKey = nil
                    model.showScanner = true
                } label: {
                    Label(i18n.t("btn.scan_qr"), systemImage: "qrcode.viewfinder")
                        .font(.headline)
                        .frame(maxWidth: .infinity, minHeight: 28)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.roundedRectangle(radius: 13))
                .controlSize(.regular)
                .accessibilityIdentifier("scan")
                .padding(.top, 24)
                codeField.padding(.top, 12)
                if let key = model.alertKey {
                    Label(i18n.t(key), systemImage: "exclamationmark.circle")
                        .font(.footnote).foregroundStyle(.red)
                        .padding(.top, 14)
                        .accessibilityIdentifier("connection-error")
                }
            }
        }
        .multilineTextAlignment(.center)
        .padding(.horizontal, 22)
        .padding(.vertical, short ? 16 : (model.knownHosts.isEmpty ? 32 : 22))
        .frame(maxWidth: .infinity)
        .background(Color(uiColor: .secondarySystemGroupedBackground),
                    in: RoundedRectangle(cornerRadius: 24, style: .continuous))
        .shadow(color: .black.opacity(scheme == .dark ? 0 : 0.045), radius: 12, y: 4)
    }

    private var codeField: some View {
        HStack(spacing: 0) {
            TextField(i18n.t("hint.ticket"), text: $model.ticketInput,
                      prompt: Text(i18n.t("hint.ticket")).foregroundStyle(.secondary))
                .frame(minHeight: 48)
                .font(.body)
                .multilineTextAlignment(.leading)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .privacySensitive()
                .focused($codeFocused)
                .submitLabel(.go)
                .onSubmit { connect() }
                .onChange(of: model.ticketInput) { _, _ in model.alertKey = nil }
                .accessibilityIdentifier("connection-code")
            if hasCode {
                Button(i18n.t("btn.clear"), systemImage: "xmark.circle.fill") {
                    model.ticketInput = ""
                    codeFocused = true
                }
                .tint(.secondary).labelStyle(.iconOnly).frame(width: 44, height: 48)
                .accessibilityIdentifier("clear-code")
                Button(action: connect) {
                    Image(systemName: "arrow.right.circle.fill")
                        .font(.title).frame(width: 44, height: 48)
                }
                .accessibilityLabel(i18n.t("btn.connect"))
                .accessibilityIdentifier("connect")
            } else {
                Button(i18n.t("btn.paste")) {
                    guard let value = UIPasteboard.general.string, value.contains("nnr1:") else {
                        model.alertKey = "status.no_clip"
                        return
                    }
                    model.ticketInput = value
                    codeFocused = false
                }
                .font(.subheadline.weight(.medium))
                .frame(minWidth: 44, minHeight: 48)
                .padding(.horizontal, 10)
                .fixedSize(horizontal: true, vertical: false)
            }
        }
        .padding(.leading, 14)
        .padding(.trailing, 4)
        .background(Color(uiColor: .tertiarySystemFill), in: RoundedRectangle(cornerRadius: 13))
        .overlay {
            RoundedRectangle(cornerRadius: 13)
                .strokeBorder(codeFocused ? Color.blue : Color.clear, lineWidth: 1.5)
                .allowsHitTesting(false)
        }
    }

    private func connect() {
        codeFocused = false
        model.connectWithTicket()
    }

    private var savedComputers: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(i18n.t("section.saved")).font(.headline).padding(.horizontal, 8)
                .accessibilityAddTraits(.isHeader)
            VStack(spacing: 0) {
                ForEach(model.knownHosts) { host in
                    Button {
                        codeFocused = false
                        model.connectPersisted(host)
                    } label: {
                        HStack(spacing: 14) {
                            Image(systemName: "desktopcomputer").font(.title3)
                                .foregroundStyle(.secondary)
                            VStack(alignment: .leading, spacing: 4) {
                                Text(host.label.isEmpty ? String(host.host_id.prefix(12)) : host.label)
                                    .foregroundStyle(.primary).font(.body.weight(.medium))
                                    .lineLimit(2).truncationMode(.middle)
                                Text(String(host.host_id.suffix(10))).font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                            }
                            Spacer(minLength: 0)
                            Image(systemName: "arrow.up.right").foregroundStyle(.blue)
                        }
                        .padding(16)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint(i18n.t("btn.reconnect"))
                    .disabled(model.connecting)
                    if host.id != model.knownHosts.last?.id { Divider().padding(.leading, 54) }
                }
            }
            .background(Color(uiColor: .secondarySystemGroupedBackground),
                        in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct MobileSettings: View {
    @ObservedObject var model: IOSAppModel
    @Environment(\.dismiss) private var dismiss
    private var i18n: NNIOSI18n { model.i18n }

    var body: some View {
        NavigationStack {
            Form {
                if !model.connected {
                    Section(i18n.t("section.network")) {
                        Picker(i18n.t("policy.label"), selection: $model.policy) {
                            ForEach(NNIOSNetworkPolicy.allCases) { policy in
                                Text(i18n.policyName(policy)).tag(policy)
                            }
                        }.pickerStyle(.navigationLink)
                            .accessibilityIdentifier("network-mode")
                        if model.policy == .allowSelfHostedWan {
                            TextField(i18n.t("relay.placeholder"), text: $model.relayUrl)
                                .keyboardType(.URL).textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .accessibilityIdentifier("relay-url")
                        }
                    }
                }
                Section(i18n.t("section.display")) {
                    Picker(i18n.t("media.fps"), selection: $model.fps) {
                        ForEach([30, 60, 120], id: \.self) { value in Text("\(value) fps").tag(value) }
                    }
                    Picker(i18n.t("media.bitrate"), selection: $model.bitrate) {
                        Text(i18n.t("media.auto")).tag(0)
                        ForEach([10, 20, 35, 50], id: \.self) { value in Text("\(value) Mbps").tag(value) }
                    }
                    Toggle(i18n.t("media.cursor"), isOn: $model.showCursor)
                }
                Section(i18n.t("section.input")) {
                    Picker(i18n.t("mode.label"), selection: $model.trackpadMode) {
                        Text(i18n.t("mode.touch")).tag(false)
                        Text(i18n.t("mode.trackpad")).tag(true)
                    }
                    if !model.connected {
                        Toggle(i18n.t("clipboard.sync"), isOn: $model.clipboardSyncEnabled)
                        Picker(i18n.t("lang.label"), selection: $model.languagePref) {
                            ForEach(NNIOSLanguagePref.allCases) { lang in
                                Text(lang.label(using: i18n)).tag(lang)
                            }
                        }.pickerStyle(.navigationLink)
                    }
                }
            }
            .navigationTitle(i18n.t("btn.settings"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(i18n.t("btn.done")) { dismiss() }.accessibilityIdentifier("settings-done")
                }
            }
        }
    }
}

#if NNREMOTE_IOS_APPLICATION
@main
#endif
public struct NNRemoteIOSAppEntry: App {
    public init() {}

    public var body: some Scene {
        WindowGroup {
            NNRemoteIOSRootView()
        }
    }
}
