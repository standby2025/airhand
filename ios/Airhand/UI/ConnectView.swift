import SwiftUI
import UIKit

extension ConnectMode {
    var icon: Image {
        switch self {
        case .control: return Image(systemName: "desktopcomputer")
        case .viewOnly: return Image(systemName: "eye")
        case .extend: return Image("ExtensionDisplay")
        case .terminal: return Image(systemName: "terminal")
        }
    }

    var hint: String {
        switch self {
        case .control: return "control_hint"
        case .viewOnly: return "view_only_hint"
        case .extend: return "extension_off"
        case .terminal: return "terminal_connect_hint"
        }
    }
}

extension SavedDevice {
    var defaultMode: ConnectMode { os == .ios ? .viewOnly : .control }
}

extension ExtensionResolution {
    /// nativeBounds 始终按竖屏报告，按当前屏幕方向排列宽高。
    @MainActor static func localScreen(_ display: UIScreen? = nil) -> Self {
        let screen = display ?? UIApplication.shared.connectedScenes.compactMap { ($0 as? UIWindowScene)?.keyWindow?.screen }.first ?? UIScreen.main
        let px = screen.nativeBounds.size
        return Self(width: Int(px.width), height: Int(px.height)).oriented(screen.bounds.width > screen.bounds.height)
    }
}

struct ExtensionOrientationPicker: View {
    @Binding var selection: ExtensionOrientation

    var body: some View {
        Picker(L.t("extension_orientation"), selection: $selection) {
            ForEach(ExtensionOrientation.allCases, id: \.self) { mode in
                Text(L.t("extension_\(mode.rawValue)")).tag(mode)
            }
        }
        .pickerStyle(.segmented)
    }
}

struct ExtensionPositionPicker: View {
    @Binding var selection: ExtensionPosition

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(L.t("extension_position")).font(.subheadline.weight(.medium))
            Picker(L.t("extension_position"), selection: $selection) {
                ForEach(ExtensionPosition.allCases, id: \.self) { side in
                    Text(L.t("extension_\(side.rawValue)")).tag(side)
                }
            }
            .pickerStyle(.segmented)
        }
    }
}

/// 首页（远程）：局域网地址 / 扫码、中转控制码，或当前命名空间的“我的设备”。
struct ConnectView: View {
    @Bindable var app: AppModel
    @State private var codeEntry = (server: "", digits: "")
    @State private var scanning = false
    @Environment(\.scenePhase) private var phase
    @FocusState private var focused: Bool
    @State private var renaming: SavedDevice?
    @State private var newName = ""
    @State private var deleting: SavedDevice?
    @State private var closingTerminal: TerminalSession?
    @State private var matchScreen = true
    @State private var localOrientation = ExtensionOrientation.follow
    @State private var position = ExtensionPosition.right
    @State private var measuredScreen: ExtensionResolution?
    @State private var followCustom = false
    @State private var width = ""
    @State private var height = ""
    @State private var sizeError = false
    @ScaledMetric(relativeTo: .caption) private var modeWidth: CGFloat = 68

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    header
                    if let s = app.session, !app.showingSession {
                        if s.phase == .live { liveCard(s) }
                        else if s.phase.isDialing && !connecting { dialingCard(s) }
                    }
                    ForEach(app.terminals, id: \.deviceId) { t in
                        if Self.showsCard(t), !app.showingTerminal { terminalCard(t) }
                    }
                    if app.devices.unsaved {
                        Text(L.t("devices_unsaved")).font(.footnote).foregroundStyle(.red)
                    }
                    codeCard.id(app.settings.controllerServer)
                    devices
                    if app.settings.relays.isEmpty { setupCard }
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 32)
                .frame(maxWidth: 640)
                .frame(maxWidth: .infinity)
            }
            .scrollDismissesKeyboard(.interactively)
            .background(background)
            .toolbar(.hidden, for: .navigationBar)
        }
        .onGeometryChange(for: CGSize.self) { $0.size } action: { _ in measuredScreen = screenResolution }
        .onChange(of: app.settings.controllerServer) { clearCode() }
        .onChange(of: phase) {
            if phase == .active, lan, app.lanAccess.denied { app.lanAccess.request() }
        }
        .sheet(isPresented: $scanning) {
            LANScanner { target in
                guard lan, !formBusy else { return }
                app.prepareLAN(target)
            }
        }
        .alert(L.t("rename"), isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
            TextField(L.t("device_name_placeholder"), text: $newName)
            Button(L.t("save")) {
                if let d = renaming { app.devices.rename(d.id, to: newName) }
                renaming = nil
            }
            Button(L.t("cancel"), role: .cancel) { renaming = nil }
        }
        .confirmationDialog(L.t("device_delete_title"), isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
                            titleVisibility: .visible, presenting: deleting) { d in
            Button(L.t("delete"), role: .destructive) { delete(d) }
        } message: { d in
            Text(L.t(d.server == LANEndpoint.server ? "lan_delete_text" : "device_delete_text", d.title))
        }
        .confirmationDialog(L.t("disconnect_title"),
                            isPresented: Binding(get: { closingTerminal != nil }, set: { if !$0 { closingTerminal = nil } }),
                            titleVisibility: .visible, presenting: closingTerminal) { t in
            Button(L.t("disconnect")) { app.closeTerminal(t) }
        } message: { t in
            Text(L.t("terminal_close_all_text", t.hostName, t.tabs.count))
        }
    }

    /// 终端还开着（连着或者在重连）：首页上显示它的卡片，点一下回去
    private static func showsCard(_ t: TerminalSession) -> Bool {
        switch t.phase {
        case .live, .reconnecting, .ended: return true
        case .waitingHost: return t.presented
        default: return false
        }
    }

    private var background: some View {
        ZStack(alignment: .top) {
            Theme.bg.ignoresSafeArea()
            RadialGradient(colors: [Theme.c1.opacity(0.35), .clear], center: .topLeading, startRadius: 0, endRadius: 420)
                .ignoresSafeArea()
            RadialGradient(colors: [Theme.c3.opacity(0.16), .clear], center: .topTrailing, startRadius: 0, endRadius: 360)
                .ignoresSafeArea()
        }
    }

    private var header: some View {
        HStack(alignment: .center) {
            HStack(spacing: 10) {
                Image("Logo").resizable().frame(width: 34, height: 34).clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                Text("Airhand").font(.system(size: 28, weight: .bold, design: .rounded)).foregroundStyle(Theme.text)
            }
            Spacer()
            if lan {
                Label(L.t("lan_title"), systemImage: "network").font(.caption.weight(.medium)).foregroundStyle(Theme.c3)
            } else { ServerPill(app: app) }
        }
        .padding(.top, 12)
    }

    private var setupCard: some View {
        Card {
            VStack(alignment: .leading, spacing: 10) {
                Label(L.t("setup_server_title"), systemImage: "server.rack").font(.headline).foregroundStyle(Theme.text)
                Text(L.t("setup_server_body")).font(.subheadline).foregroundStyle(Theme.sub)
                Button(L.t("go_settings")) { app.tab = .settings }.buttonStyle(SecondaryButtonStyle(tint: Theme.c3))
            }
        }
    }

    private func cardName(_ name: String, server: String) -> String {
        "\(name) · \(server == LANEndpoint.server ? L.t("lan_title") : app.settings.relay(server)?.label ?? server)"
    }

    private func liveCard(_ s: RemoteSession) -> some View {
        Button { app.showingSession = true } label: {
            HStack(spacing: 12) {
                DeviceIcon(os: s.os, size: 40)
                VStack(alignment: .leading, spacing: 2) {
                    Text(cardName(s.hostName, server: s.server)).font(.headline).foregroundStyle(.white)
                    Text(L.t(s.viewOnly ? "view_only" : s.extensionSize != nil ? "extension_mode" : "session_live_card"))
                        .font(.caption).foregroundStyle(.white.opacity(0.8))
                }
                Spacer()
                Image(systemName: "arrow.up.left.and.arrow.down.right").foregroundStyle(.white)
            }
            .padding(14)
            .background(Theme.gradient, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    /// 切换服务器、地址或从设备行发起时，输入框可能不再指向正在重连的会话。
    private func dialingCard(_ s: RemoteSession) -> some View {
        Card {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(cardName(Code.format(s.code), server: s.server)).font(.headline).foregroundStyle(Theme.text)
                    Text(L.t(s.phase == .connecting ? "connecting" : "session_reconnecting"))
                        .font(.caption).foregroundStyle(Theme.sub)
                }
                Spacer(minLength: 0)
                CancelConnection(connecting: true) {
                    if app.session === s { app.closeSession() }
                }
            }
        }
    }

    /// 终端还开着：点一下回到终端，右边的 × 断开连接并保留终端（先问一下）
    private func terminalCard(_ t: TerminalSession) -> some View {
        HStack(spacing: 4) {
            Button { app.showTerminal(t) } label: {
                HStack(spacing: 12) {
                    Image(systemName: "terminal").font(.title2).foregroundStyle(.white).frame(width: 40, height: 40)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(cardName(t.hostName, server: t.server)).font(.headline).foregroundStyle(.white)
                        Text(terminalStatus(t)).font(.caption).foregroundStyle(.white.opacity(0.8))
                    }
                    Spacer(minLength: 0)
                }
                .padding(.vertical, 12)
                .contentShape(Rectangle())
            }
            Button { closingTerminal = t } label: {
                Image(systemName: "xmark.circle.fill").font(.title3).foregroundStyle(.white.opacity(0.85))
                    .frame(width: 44, height: 44).contentShape(Rectangle())
            }
            .accessibilityLabel(L.t("terminal_disconnect"))
        }
        .buttonStyle(.plain)
        .padding(.leading, 14).padding(.trailing, 8)
        .background(Theme.gradient, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }

    private func terminalStatus(_ t: TerminalSession) -> String {
        switch t.phase {
        case .ended: return L.t("session_ended")
        case .waitingHost, .reconnecting: return L.t("session_reconnecting")
        default: return L.t("terminal_live_card", t.tabs.count)
        }
    }

    // ── 控制码 ──

    // 从设置页返回时，即使清空输入框的 onChange 还未执行，也不在另一个服务器上使用旧输入。
    private var lan: Bool { app.settings.controllerServer == LANEndpoint.server }
    private var endpoint: LANEndpoint? { LANEndpoint.pasted(app.lanInput) }
    private var digits: String { codeEntry.server == app.settings.controllerServer ? codeEntry.digits : "" }
    private var target: String? { lan ? endpoint?.address : Code.parse(digits) }
    private var connecting: Bool { app.connectingCode != nil && app.connectingCode == target }
    private var connectingTerminal: Bool { app.terminal(onSelectedServer: target ?? "")?.phase == .connecting }
    private var formBusy: Bool { connecting || connectingTerminal }

    private var screenResolution: ExtensionResolution { .localScreen() }

    private func chosenSize(_ screen: ExtensionResolution) -> ExtensionResolution {
        if matchScreen { return screen.selecting(localOrientation, screen: screen) }
        let size = ExtensionResolution(width: Int(width) ?? 0, height: Int(height) ?? 0, follow: followCustom)
        return followCustom ? size.oriented(screen.landscape) : size
    }

    private func setCustom(_ size: ExtensionResolution) {
        width = String(size.width)
        height = String(size.height)
        followCustom = size.follow
        sizeError = false
    }

    private func presetTitle(_ size: ExtensionResolution, screen: ExtensionResolution) -> String {
        var text = "\(size.width) × \(size.height)"
        if size.width != size.height { text += " · " + L.t(size.landscape ? "extension_landscape" : "extension_portrait") }
        if size == screen.oriented(size.landscape) { text += " · " + L.t("extension_native") }
        return text
    }

    private var resolutionFields: some View {
        let screen = measuredScreen ?? screenResolution
        let size = chosenSize(screen)
        return VStack(alignment: .leading, spacing: 8) {
            Text(L.t("extension_resolution")).font(.subheadline.weight(.medium))
            Picker(L.t("extension_resolution"), selection: $matchScreen) {
                Text(L.t("extension_local")).tag(true)
                Text(L.t("extension_custom")).tag(false)
            }
            .pickerStyle(.segmented)
            .onChange(of: matchScreen) {
                if !matchScreen && width.isEmpty && height.isEmpty {
                    let local = screen.selecting(localOrientation, screen: screen)
                    setCustom(local.valid ? ExtensionResolution(width: local.width, height: local.height) : screen.presets.first ?? screen)
                }
                sizeError = false
            }
            if matchScreen {
                Text(verbatim: "\(size.width) × \(size.height) px").monospacedDigit().font(.footnote)
            } else {
                if !screen.presets.isEmpty {
                    Menu(L.t("extension_presets")) {
                        ForEach(screen.presets, id: \.self) { preset in
                            Button(presetTitle(preset, screen: screen)) { setCustom(preset) }
                        }
                    }
                }
                HStack(spacing: 12) {
                    dimension("extension_width", value: $width, shown: size.width, size: size)
                    dimension("extension_height", value: $height, shown: size.height, size: size)
                }
            }
            if size.valid && size.width != size.height {
                ExtensionOrientationPicker(selection: Binding(get: { size.orientation }, set: { mode in
                    if matchScreen { localOrientation = mode }
                    else { setCustom(size.selecting(mode, screen: screen)) }
                }))
            }
            ExtensionPositionPicker(selection: $position)
            Text(L.t(sizeError ? "extension_invalid" : ConnectMode.extend.hint))
                .font(.footnote).foregroundStyle(sizeError ? Theme.bad : Theme.sub)
        }
    }

    private func dimension(_ label: String, value: Binding<String>, shown: Int, size: ExtensionResolution) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(L.t(label)).font(.caption)
            TextField(L.t(label), text: Binding(get: { followCustom ? String(shown) : value.wrappedValue }, set: { text in
                if followCustom { setCustom(ExtensionResolution(width: size.width, height: size.height)) }
                value.wrappedValue = text
                sizeError = false
            })).keyboardType(.numberPad).textFieldStyle(.roundedBorder)
        }
    }

    private var modePicker: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 6) {
                ForEach(ConnectMode.allCases, id: \.self) { mode in modeButton(mode) }
            }
            .frame(minWidth: 4 * modeWidth + 18)
            VStack(spacing: 6) {
                HStack(spacing: 6) { modeButton(.control, inline: true); modeButton(.viewOnly, inline: true) }
                HStack(spacing: 6) { modeButton(.extend, inline: true); modeButton(.terminal, inline: true) }
            }
        }
        .disabled(formBusy)
    }

    private func codeActions(on server: String) -> some View {
        HStack(spacing: 8) {
            Text(L.t("connect_hint")).font(.subheadline.weight(.medium)).foregroundStyle(Theme.text)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
            if formBusy {
                CancelConnection(connecting: true) {
                    if connectingTerminal, let t = app.terminal(onSelectedServer: digits) {
                        app.closeTerminal(t)
                    } else if connecting { app.closeSession() }
                }
            } else if Code.parse(digits) != nil {
                Button { submit(on: server) } label: {
                    Text(L.t("connect")).frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
                }
            } else {
                PasteButton(payloadType: String.self) { strings in
                    DispatchQueue.main.async {
                        guard app.settings.controllerServer == server else { return }
                        if let endpoint = strings.lazy.compactMap(LANEndpoint.pasted).first {
                            app.prepareLAN(endpoint)
                            return
                        }
                        guard !strings.contains(where: { $0.contains("airhand://lan/") }),
                              let code = strings.lazy.compactMap({ Code.find($0) }).first else {
                            app.show(L.t("connect_no_code_in_clipboard"))
                            return
                        }
                        codeEntry = (server, code)
                    }
                }
                .labelStyle(.titleAndIcon)
                .buttonBorderShape(.roundedRectangle(radius: 12))
                .tint(Theme.cardHi)
            }
        }
        .frame(minHeight: 44)
    }

    private func clearCode() {
        codeEntry = ("", "")
        focused = false
        sizeError = false
    }

    private var serverPicker: some View {
        let selected = app.settings.selectedRelay
        return Menu {
            Picker(L.t("settings_server"), selection: Binding(get: { app.settings.selectedServer }, set: { server in
                guard server != app.settings.selectedServer, app.settings.relay(server) != nil else { return }
                clearCode()
                app.settings.selectedServer = server
            })) {
                ForEach(app.settings.relays) { relay in
                    Text(relay.name.isEmpty ? relay.server : "\(relay.name) · \(relay.server)").tag(relay.server)
                }
            }
            .pickerStyle(.inline)
        } label: {
            HStack {
                Image(systemName: "server.rack")
                VStack(alignment: .leading, spacing: 2) {
                    Text(selected.label).lineLimit(2).truncationMode(.middle)
                    if !selected.name.isEmpty { Text(selected.server).font(.caption).foregroundStyle(Theme.sub) }
                }
                Spacer()
                Image(systemName: "chevron.up.chevron.down").font(.caption)
            }
            .frame(minHeight: 44).contentShape(Rectangle())
        }
        .accessibilityLabel("\(L.t("settings_server")) · \(selected.server)")
    }

    private var transportPicker: some View {
        Picker(L.t("lan_transport"), selection: $app.settings.useLAN) {
            Text(L.t("lan_relay")).tag(false)
            Text(L.t("lan_title")).tag(true)
        }
        .pickerStyle(.segmented)
    }

    private var lanFields: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(L.t("lan_hint")).font(.footnote).foregroundStyle(Theme.sub)
            TextField(L.t("lan_address"), text: $app.lanInput, prompt: Text(verbatim: "192.168.1.2:4434"))
                .keyboardType(.asciiCapable).textInputAutocapitalization(.never).autocorrectionDisabled()
                .font(.body.monospaced()).focused($focused).submitLabel(.go)
                .padding(12).background(Theme.cardHi, in: RoundedRectangle(cornerRadius: 12))
                .onSubmit { submitLAN() }
                .onChange(of: app.lanInput) { app.connectError = nil }
                .disabled(formBusy)
            if formBusy {
                CancelConnection(connecting: true) {
                    if connectingTerminal, let t = app.terminal(onSelectedServer: target ?? "") { app.closeTerminal(t) }
                    else if connecting { app.closeSession() }
                }
            } else {
                // 扫码、粘贴、外部链接都在这里核对完整的规范化地址（包括补上的默认端口）。
                Button { submitLAN() } label: {
                    VStack(spacing: 3) {
                        Text(L.t("connect"))
                        if let endpoint {
                            Text(verbatim: endpoint.address).font(.subheadline.monospaced())
                                .multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    .padding(.vertical, 6)
                }
                .buttonStyle(PrimaryButtonStyle(enabled: !app.lanInput.isEmpty))
                .disabled(app.lanInput.isEmpty)
                HStack {
                    Button { focused = false; scanning = true } label: {
                        Label(L.t("lan_scan"), systemImage: "qrcode.viewfinder")
                    }
                    .buttonStyle(SecondaryButtonStyle(tint: Theme.c3))
                    Spacer(minLength: 8)
                    PasteButton(payloadType: String.self) { values in
                        let pasted = values.lazy.compactMap(LANEndpoint.pasted).first
                        DispatchQueue.main.async {
                            guard lan, !formBusy else { return }
                            guard let pasted else { app.connectError = L.t("lan_invalid"); return }
                            app.lanInput = pasted.address
                            app.connectError = nil
                        }
                    }
                    .buttonBorderShape(.roundedRectangle(radius: 12))
                    .tint(Theme.cardHi)
                }
            }
            if app.lanAccess.denied { LANPermissionNote() }
        }
    }

    private func submitLAN() {
        guard lan, !formBusy else { return }
        guard let endpoint else { app.connectError = L.t("lan_invalid"); return }
        app.lanInput = endpoint.address
        connect(endpoint.address, mode: app.settings.codeMode)
    }

    private var codeCard: some View {
        let server = app.settings.controllerServer
        return Card {
            VStack(alignment: .leading, spacing: 10) {
                if !app.settings.relays.isEmpty { transportPicker }
                if !lan { serverPicker }
                modePicker
                if app.settings.codeMode == .extend {
                    resolutionFields.disabled(formBusy)
                } else {
                    Text(L.t(app.settings.codeMode.hint))
                        .font(.footnote).foregroundStyle(Theme.sub).fixedSize(horizontal: false, vertical: true)
                }
                if lan {
                    lanFields
                } else {
                    codeActions(on: server)
                    CodeBoxes(digits: digits, focused: focused, error: app.connectError != nil)
                        .contentShape(Rectangle())
                        .onTapGesture { focused = true }
                        .overlay {
                            TextField("", text: Binding(get: { digits }, set: {
                                if server == app.settings.controllerServer { codeEntry = (server, $0) }
                            }))
                                .accessibilityLabel(L.t("connect_title"))
                                .keyboardType(.numberPad)
                                .textContentType(.oneTimeCode)
                                .focused($focused)
                                .opacity(0.01)
                                .onChange(of: digits) { _, v in onDigits(v, on: server) }
                        }
                        .disabled(formBusy)
                }
                if let e = app.connectError {
                    Label(e, systemImage: "exclamationmark.circle.fill")
                        .font(.footnote).foregroundStyle(Theme.bad)
                        .fixedSize(horizontal: false, vertical: true)
                        .transition(.opacity)
                }
            }
        }
        .animation(.easeInOut(duration: 0.2), value: app.connectError)
    }

    /// 只选择控制码的连接方式；不把上次留下的控制码再提交一次。
    private func modeButton(_ mode: ConnectMode, inline: Bool = false) -> some View {
        let active = app.settings.codeMode == mode
        let layout = inline ? AnyLayout(HStackLayout(spacing: 6)) : AnyLayout(VStackLayout(spacing: 5))
        return Button {
            app.settings.codeMode = mode
            sizeError = false
            app.connectError = nil
            if mode == .extend { focused = false }
        } label: {
            layout {
                mode.icon.font(.body.weight(.medium)).frame(height: 22)
                Text(L.t(mode == .extend ? "extension_short" : mode.rawValue))
                    .font(.caption.weight(.semibold)).fixedSize(horizontal: false, vertical: true)
            }
            .foregroundStyle(active ? Color.white : Theme.sub)
            .padding(.vertical, 9)
            .frame(maxWidth: .infinity, minHeight: inline ? 48 : 62)
            .background(active ? Theme.accent : Theme.cardHi, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(L.t(mode.rawValue))
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    private func onDigits(_ v: String, on server: String) {
        guard server == app.settings.controllerServer else { return }
        // 系统粘贴也可能绕过 PasteButton；不要把 IP 的前六位当成控制码自动发给中转。
        if v.contains(".") || v.contains(":") || v.contains("[") || v.contains("/") {
            clearCode()
            if let endpoint = LANEndpoint.pasted(v) { app.prepareLAN(endpoint) }
            else { app.show(L.t("problem_invalid_code")) }
            return
        }
        let clean = String(v.filter { $0.isASCII && $0.isNumber }.prefix(6))
        if clean != v { codeEntry = (server, clean); return }
        if app.connectError != nil { app.connectError = nil }
        if clean.count == 6 { submit(on: server) }
    }

    private func submit(on server: String) {
        guard server == app.settings.controllerServer else { return }
        guard let code = Code.parse(digits) else {
            if digits.count == 6 { app.connectError = L.t("problem_invalid_code") }
            return
        }
        connect(code, mode: app.settings.codeMode)
    }

    private func connect(_ code: String, mode: ConnectMode) {
        guard !app.controller.address.isEmpty, app.controller.address == app.settings.controllerServer else { return }
        focused = false
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        switch mode {
        case .control, .viewOnly:
            app.connect(code: code, mode: mode == .viewOnly ? .viewOnly : .desktop)
        case .terminal:
            app.connect(code: code, mode: .terminal)
        case .extend:
            let screen = screenResolution
            // 从菜单打开扩展屏时不使用表单中已隐藏的自定义尺寸。
            var size = app.settings.codeMode == .extend ? chosenSize(screen) : screen.selecting(.follow, screen: screen)
            if app.settings.codeMode == .extend { size.position = position }
            guard size.valid else {
                sizeError = true
                if target != code { app.show(L.t("extension_invalid")) }
                return
            }
            app.connect(code: code, mode: .extensionDisplay(size))
        }
    }

    // ── 我的设备 ──

    private var devices: some View {
        let list = app.devices.devices(on: app.controller.address)
        return VStack(alignment: .leading, spacing: 10) {
            SectionTitle(text: L.t("my_devices"))
            if list.isEmpty {
                Card {
                    HStack(spacing: 12) {
                        Image(systemName: "sparkles.tv").font(.title2).foregroundStyle(Theme.faint)
                        Text(L.t("my_devices_empty")).font(.subheadline).foregroundStyle(Theme.sub)
                    }
                }
            } else {
                ForEach(list) { d in
                    DeviceRow(app: app, device: d, connect: { mode in
                        guard d.id == deviceKey(app.controller.address, d.code) else { return }
                        connect(d.code, mode: mode)
                    }, rename: { newName = d.title; renaming = d }, remove: { deleting = d })
                }
            }
        }
    }

    private func delete(_ d: SavedDevice) {
        if app.session?.deviceId == d.id { app.closeSession() }
        if let t = app.terminals.first(where: { $0.deviceId == d.id }) { app.closeTerminal(t) }
        app.devices.remove(d.id)
        app.show(L.t("device_deleted", d.title), action: L.t("undo")) { app.devices.restore(d) }
    }
}

/// 6 个数字格子
struct CodeBoxes: View {
    let digits: String
    let focused: Bool
    let error: Bool

    var body: some View {
        HStack(spacing: 8) {
            ForEach(0..<6, id: \.self) { i in
                let ch = i < digits.count ? String(digits[digits.index(digits.startIndex, offsetBy: i)]) : ""
                let active = focused && i == min(digits.count, 5)
                ZStack {
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(Theme.cardHi)
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .stroke(error ? Theme.bad.opacity(0.8) : (active ? Theme.c2 : Theme.stroke), lineWidth: active || error ? 2 : 1)
                    Text(ch).font(.system(size: 26, weight: .semibold, design: .rounded)).monospacedDigit().foregroundStyle(Theme.text)
                    if active && ch.isEmpty {
                        RoundedRectangle(cornerRadius: 1).fill(Theme.c3).frame(width: 2, height: 24)
                            .modifier(Blink())
                    }
                }
                .frame(height: 58)
                if i == 2 { Spacer().frame(width: 6) }
            }
        }
    }
}

private struct Blink: ViewModifier {
    @State private var on = true
    func body(content: Content) -> some View {
        content.opacity(on ? 1 : 0).onAppear {
            withAnimation(.easeInOut(duration: 0.55).repeatForever()) { on = false }
        }
    }
}

/// 与服务器的连接状态
struct ServerPill: View {
    let app: AppModel

    var body: some View {
        switch app.controller.server {
        case .connected: StatusPill(color: Theme.good, text: L.t("server_online"))
        case .connecting: StatusPill(color: Theme.warn, text: L.t("server_connecting"), spinning: true)
        case .disconnected: StatusPill(color: Theme.bad, text: L.t("server_offline"))
        }
    }
}

private struct CancelConnection: View {
    let connecting: Bool
    let cancel: () -> Void

    var body: some View {
        Button(action: cancel) {
            HStack(spacing: 6) {
                if connecting { ProgressView().controlSize(.small).accessibilityLabel(L.t("connecting")) }
                Text(L.t("cancel"))
            }
            .padding(.horizontal, 8).frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
        }
    }
}

/// 设备名、终端、更多是独立点击区域。长按设备名和点更多打开同一组操作。
private struct DeviceRow: View {
    let app: AppModel
    let device: SavedDevice
    let connect: (ConnectMode) -> Void
    let rename: () -> Void
    let remove: () -> Void

    private var session: RemoteSession? { app.session?.deviceId == device.id ? app.session : nil }
    private var terminal: TerminalSession? { app.terminals.first(where: { $0.deviceId == device.id }) }

    private var terminalWaiting: Bool {
        if let terminal, !terminal.presented, case .waitingHost = terminal.phase { return true }
        return false
    }

    private var waiting: Bool {
        if case .waitingHost = session?.phase { return true }
        return terminalWaiting
    }

    private var connecting: Bool { session?.phase.isDialing == true || terminal?.phase == .connecting }

    private var online: Bool? {
        guard !connecting, !waiting else { return nil }
        if case .reconnecting = session?.phase { return nil }
        if case .reconnecting = terminal?.phase { return nil }
        if case .waitingHost = terminal?.phase { return nil }
        return app.controller.deviceWatch.presence[device.id]
    }

    private func connectAction(_ mode: ConnectMode) -> some View {
        Button { connect(mode) } label: {
            Label { Text(L.t(mode == .terminal ? "terminal_open" : mode.rawValue)) } icon: { mode.icon }
        }
    }

    @ViewBuilder private var actions: some View {
        Section {
            if device.os != .ios { connectAction(.control) }
            connectAction(.viewOnly)
            if !device.os.isPhone { connectAction(.terminal) }
            if device.os == .windows || device.os == .mac { connectAction(.extend) }
        }
        if !device.os.isPhone {
            Section {
                if device.os == .windows || device.os == .mac {
                    Toggle(L.t("device_auto_privacy"), isOn: Binding(
                        get: { device.autoPrivacy },
                        set: { app.devices.setAutoPrivacy(device.id, on: $0) }
                    ))
                }
                Toggle(L.t("device_auto_host_mute"), isOn: Binding(
                    get: { device.autoHostMute },
                    set: { app.devices.setAutoHostMute(device.id, on: $0) }
                ))
            }
        }
        Section {
            Button(action: rename) { Label(L.t("rename"), systemImage: "pencil") }
            Button {
                UIPasteboard.general.string = Code.format(device.code)
                app.show(L.t("copied"))
            } label: { Label(L.t(device.server == LANEndpoint.server ? "lan_copy" : "copy_code"), systemImage: "doc.on.doc") }
            Button(role: .destructive, action: remove) { Label(L.t("delete"), systemImage: "trash") }
        }
    }

    var body: some View {
        HStack(spacing: 0) {
            Button { connect(device.defaultMode) } label: {
                HStack(spacing: 10) {
                    DeviceIcon(os: device.os, size: 40)
                        .overlay(alignment: .bottomTrailing) {
                            if let online {
                                Circle()
                                    .fill(online ? Theme.good : Color.gray)
                                    .frame(width: 13, height: 13)
                                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
                                    .accessibilityHidden(true)
                                    .allowsHitTesting(false)
                            }
                        }
                    VStack(alignment: .leading, spacing: 3) {
                        Text(device.title).font(.headline).foregroundStyle(Theme.text).lineLimit(1)
                        if waiting {
                            Text(L.t("device_waiting")).font(.caption).foregroundStyle(Theme.warn)
                        } else {
                            HStack(spacing: 0) {
                                Text("\(Code.format(device.code)) · \(L.t(device.defaultMode.rawValue))").layoutPriority(1)
                                if device.lastConnected > 0 {
                                    Text(" · \(relativeTime(device.lastConnected))").lineLimit(1)
                                }
                            }
                            .font(.caption).foregroundStyle(Theme.sub)
                        }
                    }
                }
                .padding(.leading, 12).padding(.vertical, 12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(Text(verbatim: online.map { L.t($0 ? "device_online" : "device_offline") } ?? ""))
            .disabled(connecting || waiting)
            .contextMenu { if !connecting && !waiting { actions } }
            if connecting || waiting {
                CancelConnection(connecting: connecting) {
                    if session?.phase.isDialing == true {
                        app.closeSession()
                    } else if let terminal, terminalWaiting || terminal.phase == .connecting {
                        app.closeTerminal(terminal)
                    } else if waiting, session != nil { app.closeSession() }
                }
            } else {
                if !device.os.isPhone {
                    Button { connect(.terminal) } label: {
                        Image(systemName: "terminal").font(.body.weight(.semibold)).foregroundStyle(Theme.c3)
                            .frame(width: 44, height: 44).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("\(device.title) · \(L.t("terminal_open"))")
                }
                Menu { actions } label: {
                    Image(systemName: "ellipsis").font(.body.weight(.semibold)).foregroundStyle(Theme.sub)
                        .frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .accessibilityLabel("\(device.title) · \(L.t("menu_more"))")
                .menuOrder(.fixed)
            }
        }
        .padding(.trailing, 4)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(waiting ? Theme.warn.opacity(0.4) : Theme.stroke)
            .allowsHitTesting(false))
    }
}

/// 输入配对码（对方要求配对、或者对方的身份变了）
struct PairingSheet: View {
    let app: AppModel
    let request: AppModel.PairingRequest
    @State private var code = ""
    @FocusState private var focused: Bool
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack {
                Text(L.t("pairing_title")).font(.title2.weight(.bold)).foregroundStyle(Theme.text)
                Spacer()
                Button { dismiss() } label: { Image(systemName: "xmark.circle.fill").font(.title2).foregroundStyle(Theme.faint) }
            }
            if request.server == LANEndpoint.server {
                Label(request.code, systemImage: "network").font(.subheadline.monospaced()).foregroundStyle(Theme.sub)
                if app.lanAccess.denied { LANPermissionNote() }
            } else {
                Label(request.server, systemImage: "server.rack").font(.subheadline).foregroundStyle(Theme.sub)
            }
            Label(Messages.problem(request.problem), systemImage: request.problem.kind == "hostKeyChanged" ? "exclamationmark.shield.fill" : "lock.shield.fill")
                .font(.subheadline)
                .foregroundStyle(request.problem.kind == "pairingRequired" ? Theme.sub : Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
            CodeBoxes(digits: code, focused: focused, error: false)
                .contentShape(Rectangle())
                .onTapGesture { focused = true }
                .overlay {
                    TextField("", text: $code).keyboardType(.numberPad).textContentType(.oneTimeCode).focused($focused).opacity(0.01)
                        .onChange(of: code) { _, v in
                            let c = String(v.filter { $0.isASCII && $0.isNumber }.prefix(6))
                            if c != v { code = c } else if c.count == 6 { submit() }
                        }
                }
            Text(L.t("pairing_hint")).font(.footnote).foregroundStyle(Theme.sub)
            Button(L.t("connect")) { submit() }
                .buttonStyle(PrimaryButtonStyle(enabled: code.count == 6))
                .disabled(code.count != 6)
            Spacer()
        }
        .padding(24)
        .background(Theme.bg.ignoresSafeArea())
        .onAppear { focused = true }
    }

    private func submit() {
        guard code.count == 6, request.server == app.controller.address, request.server == app.settings.controllerServer,
              !request.server.isEmpty else { return }
        dismiss()
        app.connect(code: request.code, pairing: code, mode: request.mode)
    }
}
