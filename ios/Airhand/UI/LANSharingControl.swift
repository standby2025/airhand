import SwiftUI

/// 这里只改下一次或当前广播的目标。换端口需要更换注册 token，但不更换局域网身份。
struct LANSharingControl: View {
    let app: AppModel
    @State private var port: String
    @State private var pending: Change?
    @State private var paired = 0
    @State private var confirmForget = false
    @FocusState private var focused: Bool

    init(app: AppModel) {
        self.app = app
        _port = State(initialValue: String(app.settings.lanPort))
    }

    private var enabled: Bool { app.settings.lanEnabled }
    private var parsed: Int? { LANEndpoint.parsePort(port) }
    private var changed: Bool { port != String(app.settings.lanPort) }
    private var offline: Bool { !enabled || !app.sharing }

    private struct Change: Equatable {
        let wasEnabled: Bool
        let oldPort: Int
        let enabled: Bool
        let port: Int
        let broadcast: String?
        let token: String?
        let last: Bool

        var action: String {
            if wasEnabled == enabled { return L.t("lan_change_port") }
            return L.t(enabled ? "lan_enable" : "lan_disable")
        }

        var message: String {
            if !enabled {
                if broadcast == nil { return L.t("lan_disable_next") }
                return L.t(last ? "lan_disable_last" : "lan_disable_live")
            }
            if wasEnabled { return L.t("lan_port_live", port) }
            return L.t(broadcast == nil ? "lan_enable_next" : "lan_enable_live", port)
        }
    }

    private func change(to enabled: Bool, port: Int, host: HostLive?) -> Change {
        let current = host?.isLive == true ? host : nil
        return Change(wasEnabled: self.enabled, oldPort: app.settings.lanPort, enabled: enabled, port: port,
                      broadcast: current?.broadcast, token: current?.relays[LANEndpoint.server]?.token,
                      last: app.settings.sharedServers == [LANEndpoint.server])
    }

    private func apply(_ request: Change) {
        guard request == change(to: request.enabled, port: request.port, host: HostLive.load()) else {
            app.show(L.t("share_changed"))
            return
        }
        app.setSharing(LANEndpoint.server, enabled: request.enabled, broadcast: request.broadcast,
                       token: request.token, lanPort: request.port)
        port = String(app.settings.lanPort)
    }

    private func savePort() {
        guard changed, let parsed else { return }
        focused = false
        if parsed == app.settings.lanPort { port = String(parsed); return }
        let request = change(to: enabled, port: parsed, host: app.hostLive)
        if enabled && request.broadcast != nil { pending = request }
        else { apply(request) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Toggle(isOn: Binding(get: { enabled }, set: { on in
                guard on != enabled, !on || parsed != nil else { return }
                focused = false
                pending = change(to: on, port: on ? parsed ?? app.settings.lanPort : app.settings.lanPort, host: app.hostLive)
            })) {
                Label(L.t("lan_sharing"), systemImage: "network").font(.headline).foregroundStyle(Theme.text)
            }
            Text(L.t("lan_share_hint")).font(.footnote).foregroundStyle(Theme.sub)
            HStack(spacing: 10) {
                Text(L.t("lan_port")).font(.subheadline)
                Spacer(minLength: 4)
                TextField(L.t("lan_port"), text: $port)
                    .keyboardType(.numberPad).textFieldStyle(.roundedBorder)
                    .font(.body.monospacedDigit()).multilineTextAlignment(.trailing).frame(maxWidth: 104)
                    .focused($focused).onSubmit { savePort() }
                if changed {
                    Button(L.t("save")) { savePort() }.disabled(parsed == nil)
                }
            }
            if parsed == nil { Text(L.t("lan_port_invalid")).font(.footnote).foregroundStyle(Theme.bad) }
            if enabled && app.lanAccess.denied { LANPermissionNote() }
            if offline && paired > 0 {
                Button(L.t("share_forget_paired", paired)) { confirmForget = true }
                    .font(.subheadline.weight(.semibold))
                    .confirmationDialog(L.t("share_forget_paired_title"), isPresented: $confirmForget, titleVisibility: .visible) {
                        Button(L.t("forget"), role: .destructive) {
                            app.forgetPaired(LANEndpoint.server)
                            paired = PairingFile.pairedCount(LANEndpoint.server)
                        }
                    } message: { Text(L.t("lan_title") + "\n\n" + L.t("share_forget_paired_text")) }
            }
        }
        .onChange(of: offline, initial: true) {
            if offline { paired = PairingFile.pairedCount(LANEndpoint.server) }
        }
        .onChange(of: app.settings.lanPort) { port = String(app.settings.lanPort) }
        .alert(pending?.action ?? "", isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
               presenting: pending) { request in
            Button(request.action, role: request.wasEnabled ? .destructive : nil) { apply(request) }
            Button(L.t("cancel"), role: .cancel) {}
        } message: { request in Text(request.message) }
    }
}
