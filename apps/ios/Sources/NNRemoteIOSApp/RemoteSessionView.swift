import SwiftUI
#if canImport(NNRemoteIOSCore)
import NNRemoteIOSCore
#endif

struct RemoteSessionView: View {
    @ObservedObject var model: IOSAppModel
    @State private var showShortcuts = false
    @State private var showPreferences = false
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.verticalSizeClass) private var verticalSizeClass
    private var compact: Bool { verticalSizeClass == .compact }
    private var i18n: NNIOSI18n { model.i18n }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Button {
                    model.refreshWindows()
                    model.showWindowPicker = true
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "macwindow.on.rectangle")
                        Text(model.activeTargetTitle).font(.subheadline.weight(.medium)).lineLimit(1)
                        Image(systemName: "chevron.down").font(.caption2.bold())
                    }
                    .frame(minHeight: 44)
                }
                .accessibilityHint(i18n.t("btn.windows"))
                .disabled(model.switchingTarget)
                Spacer(minLength: 0)
                Text(model.pathBadge)
                    .lineLimit(1).font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                if compact { actions.frame(width: 276) }
                iconButton("btn.disconnect", "xmark.circle.fill") { model.disconnect() }
                    .foregroundStyle(.red)
            }
            .padding(.leading, 16).padding(.trailing, 4)
            .background(.thinMaterial)

            ZStack {
                Color.black
                IOSMetalVideoRepresentable(canvas: model.canvas, trackpadMode: model.trackpadMode)
                    // The native view and its touch coordinate space use the same fitted rectangle.
                    .aspectRatio(model.videoAspect ?? 16.0 / 9.0, contentMode: .fit)
                if model.videoAspect == nil || model.switchingTarget || model.alertKey != nil { Color.black }
                if let key = model.alertKey {
                    Button {
                        model.refreshWindows()
                        model.showWindowPicker = true
                    } label: {
                        Label(i18n.t(key), systemImage: "macwindow.on.rectangle")
                            .font(.subheadline)
                            .padding(16).background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
                    }
                } else if model.videoAspect == nil || model.switchingTarget {
                    ProgressView().accessibilityLabel(i18n.t("status.connecting"))
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)

            VStack(spacing: 0) {
                if showShortcuts {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            key("Esc", 0x29)
                            key("Tab", 0x2B)
                            key("Ctrl", 0xE0, modifier: true)
                            key("Alt", 0xE2, modifier: true)
                            key("Cmd", 0xE3, modifier: true)
                            key("Shift", 0xE1, modifier: true)
                            key("←", 0x50)
                            key("↑", 0x52)
                            key("↓", 0x51)
                            key("→", 0x4F)
                        }.padding(.horizontal, 10).padding(.vertical, 5)
                    }
                    Divider()
                }
                if !compact { actions }
            }
            .frame(maxWidth: .infinity)
            .background(.thinMaterial)
        }
        .buttonStyle(.plain)
        .background(.black)
        .environment(\.colorScheme, .dark)
        .sheet(isPresented: $model.showWindowPicker) { windowPicker }
        .sheet(isPresented: $model.showClipboardSheet) { clipboardSheet }
        .sheet(isPresented: $showPreferences) { MobileSettings(model: model) }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active { model.releaseModifiers() }
        }
    }

    private var actions: some View {
        HStack(spacing: 0) {
            iconButton("btn.keyboard", "keyboard") { model.canvas.toggleSoftKeyboard() }
            Spacer(minLength: 0)
            iconButton("btn.shortcuts", "command") {
                if showShortcuts { model.releaseModifiers() }
                showShortcuts.toggle()
            }.foregroundStyle(showShortcuts ? Color.blue : Color.primary)
            Spacer(minLength: 0)
            iconButton(model.trackpadMode ? "mode.trackpad" : "mode.touch",
                       model.trackpadMode ? "rectangle.and.hand.point.up.left" : "hand.tap") {
                model.trackpadMode.toggle()
            }
            Spacer(minLength: 0)
            iconButton("btn.right_click", "computermouse") { model.canvas.sendRightClickAtCursor() }
            Spacer(minLength: 0)
            Menu {
                Button(i18n.t("btn.clipboard"), systemImage: "doc.on.clipboard") {
                    model.showClipboardSheet = true
                }
                displayMenus
                Button(i18n.t("btn.settings"), systemImage: "slider.horizontal.3") { showPreferences = true }
            } label: {
                Image(systemName: "ellipsis.circle").font(.title3).frame(width: 48, height: 48)
            }
            .accessibilityLabel(i18n.t("btn.more"))
        }.padding(.horizontal, 10).frame(maxWidth: 510)
    }

    private func iconButton(_ key: String, _ icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon).font(.title3).frame(width: 48, height: 48).contentShape(Rectangle())
        }
        .accessibilityLabel(i18n.t(key))
    }

    private func key(_ title: String, _ hid: UInt32, modifier: Bool = false) -> some View {
        Button {
            if modifier { model.toggleModifier(hid: hid) } else { model.tapVirtualKey(hid: hid) }
        } label: {
            Text(title).font(.subheadline.weight(.medium))
                .padding(.horizontal, 10)
                .frame(minWidth: 44, minHeight: 44)
                .background(model.activeMods.contains(hid) ? Color.blue : Color.white.opacity(0.12),
                            in: RoundedRectangle(cornerRadius: 10))
        }
        .accessibilityAddTraits(model.activeMods.contains(hid) ? .isSelected : [])
    }

    @ViewBuilder private var displayMenus: some View {
        if let modes = model.remoteDisplayModes, !modes.modes.isEmpty {
            Menu("\(i18n.t("btn.res")) · \(modes.current_width)×\(modes.current_height)") {
                Button(i18n.t("res.match_client")) { model.matchThisDeviceResolution() }
                if modes.native_width > 0 && modes.native_height > 0 {
                    Button("\(i18n.t("res.restore")) · \(modes.native_width)×\(modes.native_height)") {
                        model.applyRemoteDisplayMode(width: 0, height: 0, refreshHz: 0)
                    }
                }
                Divider()
                ForEach(modes.modes.prefix(12), id: \.self) { mode in
                    Button {
                        model.applyRemoteDisplayMode(width: mode.width, height: mode.height, refreshHz: mode.refresh_hz)
                    } label: {
                        let title = "\(mode.width)×\(mode.height) · \(mode.refresh_hz) Hz"
                        if mode.width == modes.current_width && mode.height == modes.current_height
                            && mode.refresh_hz == modes.current_refresh_hz {
                            Label(title, systemImage: "checkmark")
                        } else { Text(title) }
                    }
                }
            }
        }
        if let scale = model.remoteDisplayScale, !scale.supported_scales_pct.isEmpty {
            Menu("\(i18n.t("btn.scale")) · \(scale.current_scale_pct)%") {
                ForEach(scale.supported_scales_pct, id: \.self) { pct in
                    Button { model.applyRemoteDisplayScale(pct) } label: {
                        let rec = pct == scale.recommended_scale_pct ? " (\(i18n.t("scale.rec")))" : ""
                        if pct == scale.current_scale_pct {
                            Label("\(pct)%\(rec)", systemImage: "checkmark")
                        } else { Text("\(pct)%\(rec)") }
                    }
                }
            }
        }
    }

    private var windowPicker: some View {
        NavigationStack {
            List {
                Button {
                    model.showWindowPicker = false
                    model.subscribeFullDisplay()
                } label: {
                    Label(i18n.t("target.fullscreen_primary"), systemImage: "desktopcomputer")
                }
                ForEach(model.remoteWindows) { win in
                    Button {
                        model.showWindowPicker = false
                        model.subscribeWindow(win)
                    } label: {
                        Label {
                            VStack(alignment: .leading, spacing: 3) {
                                Text(win.title).lineLimit(2)
                                Text("\(win.logical_rect.width)×\(win.logical_rect.height)")
                                    .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                            }
                        } icon: {
                            Image(systemName: "macwindow")
                        }
                    }
                    .disabled(win.protected_content)
                }
            }
            .navigationTitle(i18n.t("picker.title"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(i18n.t("btn.cancel")) { model.showWindowPicker = false }
                }
                ToolbarItem(placement: .primaryAction) {
                    if model.loadingWindows { ProgressView() }
                    else { Button(i18n.t("btn.refresh"), systemImage: "arrow.clockwise") { model.refreshWindows() } }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private var clipboardSheet: some View {
        NavigationStack {
            Form {
                TextEditor(text: $model.clipboardDraft)
                    .frame(minHeight: 130).privacySensitive()
                Button(i18n.t("clip.send")) {
                    model.sendClipboardDraft()
                    model.showClipboardSheet = false
                }
                .disabled(model.clipboardDraft.isEmpty)
            }
            .navigationTitle(i18n.t("clip.title"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(i18n.t("btn.cancel")) { model.showClipboardSheet = false }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}
