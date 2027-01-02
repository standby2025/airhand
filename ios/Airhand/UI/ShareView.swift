import ReplayKit
import SwiftUI
import UIKit
import UserNotifications

/// 共享本机：用系统的屏幕广播（ReplayKit）把这台 iPhone / iPad 的屏幕和声音给别人看。
/// 网络部分在广播扩展里（App 切到后台也照样共享），这里显示它的状态、发命令给它。
struct ShareView: View {
    @Bindable var app: AppModel
    @State private var confirmKick = false
    @State private var confirmStop = false
    @Environment(\.scenePhase) private var phase

    private var enabled: [Relay] { app.settings.relays.filter(\.share) }
    private var hasTargets: Bool { !app.settings.sharedServers.isEmpty }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if let live = app.hostLive, live.running {
                        // 扩展被系统直接杀掉时没有最后一次通知，也要按心跳过期时间收起凭据。
                        TimelineView(.periodic(from: .now, by: 1)) { _ in
                            if live.isLive { sharing(live) } else { intro }
                        }
                    } else {
                        intro
                    }
                }
                .padding(20)
                .frame(maxWidth: 640)
                .frame(maxWidth: .infinity)
            }
            .background(
                ZStack {
                    Theme.bg
                    RadialGradient(colors: [Theme.c3.opacity(0.22), .clear], center: .top, startRadius: 0, endRadius: 420)
                }.ignoresSafeArea()
            )
            .navigationTitle(L.t("tab_share"))
        }
        .onChange(of: app.hostLive?.broadcast) { confirmStop = false; confirmKick = false }
        .onAppear { requestPermissions() }
        .onChange(of: phase) { requestPermissions() }
        .onChange(of: app.settings.lanEnabled) { requestPermissions() }
        .onChange(of: app.hostLive?.relays[LANEndpoint.server]?.addresses) { _, addresses in
            // 开启共享时可能尚未连上 Wi-Fi；扩展后来找到可监听的地址时也只在前台申请。
            if app.tab == .share, phase == .active, addresses?.isEmpty == false { app.lanAccess.request() }
        }
    }

    private func requestPermissions() {
        guard app.tab == .share, phase == .active, hasTargets else { return }
        if app.settings.lanEnabled { app.lanAccess.request() }
        // 有设备连上来时广播扩展会发通知：在这里（要共享的时候）才问
        #if DEBUG
        if UserDefaults.standard.bool(forKey: "AirhandNoNotify") { return }
        #endif
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { _, _ in }
    }

    private var settingsButton: some View {
        Button { app.tab = .settings } label: {
            Label(L.t("share_manage_servers"), systemImage: "server.rack").frame(maxWidth: .infinity)
        }
        .buttonStyle(SecondaryButtonStyle(tint: Theme.c3))
    }

    private var intro: some View {
        VStack(alignment: .leading, spacing: 18) {
            Card(padding: 20) {
                VStack(alignment: .leading, spacing: 14) {
                    ZStack {
                        Circle().fill(Theme.softGradient).frame(width: 64, height: 64)
                        Image(systemName: "dot.radiowaves.left.and.right").font(.system(size: 28, weight: .semibold)).foregroundStyle(.white)
                    }
                    Text(L.t("share_intro_title")).font(.title3.weight(.bold)).foregroundStyle(Theme.text)
                    Text(L.t("share_intro_body")).font(.subheadline).foregroundStyle(Theme.sub)
                    Label(L.t("share_view_only"), systemImage: "eye").font(.footnote).foregroundStyle(Theme.sub)
                    Label(L.t("share_audio_note"), systemImage: "speaker.wave.2").font(.footnote).foregroundStyle(Theme.sub)
                }
            }
            Card { LANSharingControl(app: app) }
            if !hasTargets {
                Label(L.t("share_ext_no_server"), systemImage: "server.rack").foregroundStyle(Theme.sub)
            } else {
                if !enabled.isEmpty {
                    Card {
                        VStack(alignment: .leading, spacing: 12) {
                            SectionTitle(text: L.t("share_targets", enabled.count))
                            ForEach(enabled) { relay in RelayHeading(relay: relay) }
                        }
                    }
                }
                if SharedStore.hasGroup {
                    BroadcastButton(title: L.t("share_start")).frame(height: 56)
                    Text(L.t("share_start_hint")).font(.footnote).foregroundStyle(Theme.sub).frame(maxWidth: .infinity)
                } else {
                    Label(L.t("share_no_group"), systemImage: "exclamationmark.triangle.fill").font(.footnote).foregroundStyle(Theme.warn)
                }
            }
            settingsButton
        }
    }

    private func sharing(_ live: HostLive) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            Label(L.t("share_view_only"), systemImage: "eye").font(.footnote).foregroundStyle(Theme.sub)
            Button { confirmStop = true } label: {
                Label(L.t("share_stop"), systemImage: "stop.circle.fill").frame(maxWidth: .infinity)
            }
            .buttonStyle(SecondaryButtonStyle(tint: Theme.bad))
            .confirmationDialog(L.t("share_stop_title"), isPresented: $confirmStop, titleVisibility: .visible) {
                Button(L.t("share_stop"), role: .destructive) {
                    HostCommand(op: "stop").send(in: live.broadcast)
                }
            } message: { Text(L.t("share_stop_text")) }
            if app.settings.sharedServers.count > 1 && !live.viewers.isEmpty {
                Button(L.t("share_kick_all")) { confirmKick = true }
                    .font(.subheadline.weight(.semibold)).foregroundStyle(Theme.bad)
                    .confirmationDialog(L.t("share_kick_all"), isPresented: $confirmKick, titleVisibility: .visible) {
                        Button(L.t("share_kick_all"), role: .destructive) {
                            HostCommand(op: "kickAll").send(in: live.broadcast)
                        }
                    } message: { Text(L.t("share_kick_text")) }
            }
            settingsButton
            if !app.settings.lanEnabled { Card { LANSharingControl(app: app) } }
            ForEach(app.settings.sharedServers, id: \.self) { server in
                ShareCard(app: app, server: server, registration: live.relays[server])
            }
        }
    }
}

private struct RelayHeading: View {
    let relay: Relay

    var body: some View {
        HStack {
            Image(systemName: "server.rack").foregroundStyle(Theme.c3)
            VStack(alignment: .leading, spacing: 3) {
                Text(relay.label).font(.headline).foregroundStyle(Theme.text)
                if !relay.name.isEmpty { Text(relay.server).font(.subheadline).foregroundStyle(Theme.sub) }
            }
        }
    }
}

private struct RelayCodes: Equatable {
    let token: String
    let control: String
    let pairing: String
}

private extension HostLive.Registration {
    var ready: Bool { server == "connected" && serverProblem == nil && !token.isEmpty }

    var pairing: String? {
        guard ready, !pairingLocked, let pairingCode, pairingCode.count == 6,
              pairingCode.allSatisfy({ $0.isASCII && $0.isNumber }) else { return nil }
        return Code.format(pairingCode)
    }

    var codes: RelayCodes? {
        guard let pairing, let code, let control = Code.parse(String(code)) else { return nil }
        return RelayCodes(token: token, control: Code.format(control), pairing: pairing)
    }
}

private struct ShareCard: View {
    let app: AppModel
    let server: String
    let registration: HostLive.Registration?
    private var lan: Bool { server == LANEndpoint.server }
    @State private var pending: Request?
    @State private var invite: RelayInvite?
    @State private var changingControl = false
    @State private var changingPairing = false

    private enum Action {
        case changeCode, changePairing, forget, disconnect, copy, share

        func label(lan: Bool) -> String {
            switch self {
            case .changeCode: return L.t("share_new_code")
            case .changePairing: return L.t("share_pairing_new")
            case .forget: return L.t("forget")
            case .disconnect: return L.t(lan ? "lan_kick" : "share_kick_relay")
            case .copy: return L.t("copy_code")
            case .share: return L.t("share")
            }
        }

        func message(lan: Bool) -> String {
            switch self {
            case .changeCode: return L.t("share_new_code_text")
            case .changePairing: return L.t(lan ? "lan_pairing_new_text" : "share_pairing_new_text")
            case .forget: return L.t("share_forget_paired_text")
            case .disconnect: return L.t(lan ? "lan_kick_text" : "share_kick_relay_text")
            case .copy: return L.t("share_copy_text")
            case .share: return L.t("share_invite_text")
            }
        }
    }

    private struct Request {
        let action: Action
        let snapshot: HostLive.Registration
    }

    var body: some View {
        Card {
            VStack(alignment: .leading, spacing: 14) {
                if lan { LANSharingControl(app: app) }
                else if let relay = app.settings.relay(server) { RelayHeading(relay: relay) }
                status
                if let registration {
                    if registration.ready && !(lan && app.lanAccess.denied) {
                        if lan { lanAccess(registration) } else { relayAccess(registration) }
                    }
                    if registration.ready || lan { management(registration) }
                    Divider().overlay(Theme.stroke)
                    viewers(registration)
                }
                if let relay = app.settings.relay(server) { RelaySharingControl(app: app, relay: relay, stopOnly: true) }
            }
        }
        .alert(pending?.action.label(lan: lan) ?? "", isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
               presenting: pending) { request in
            Button(request.action.label(lan: lan), role: request.action == .copy || request.action == .share ? nil : .destructive) {
                perform(request)
            }
            Button(L.t("cancel"), role: .cancel) {}
        } message: { request in
            Text((lan ? L.t("lan_title") : server) + "\n\n" + request.action.message(lan: lan))
        }
        .sheet(item: $invite) { InviteSheet(source: $0) }
        .onChange(of: registration) { old, next in
            let replaced = old?.token != next?.token
            if replaced { pending = nil }
            if old?.codes != next?.codes { invite = nil }
            if replaced || old?.code != next?.code { changingControl = false }
            if replaced || old?.pairingCode != next?.pairingCode { changingPairing = false }
        }
    }

    @ViewBuilder private var status: some View {
        if lan && app.lanAccess.denied {
            StatusPill(color: Theme.bad, text: L.t("lan_unavailable"))
        } else if let registration, registration.ready {
            StatusPill(color: Theme.good, text: L.t(registration.viewers.isEmpty ? "share_ready" : "share_sharing"))
        } else if registration?.server == "disconnected" || registration?.serverProblem != nil {
            StatusPill(color: Theme.bad, text: L.t(lan ? "lan_unavailable" : "server_offline"))
            if lan {
                Text(L.t("lan_network_hint")).font(.footnote).foregroundStyle(Theme.warn)
            } else if let problem = registration?.serverProblem {
                Text(problem).font(.footnote).foregroundStyle(Theme.warn)
            }
        } else {
            StatusPill(color: Theme.warn, text: L.t(lan ? "lan_starting" : "share_connecting"), spinning: true)
        }
    }

    @ViewBuilder private func lanAccess(_ live: HostLive.Registration) -> some View {
        let endpoints = (live.addresses ?? []).compactMap { LANEndpoint($0) }.filter { $0.port == app.settings.lanPort }
        if live.pairingLocked {
            Label(L.t("share_pairing_locked"), systemImage: "lock.fill").font(.footnote).foregroundStyle(Theme.warn)
        } else if !changingPairing, let pairing = live.pairing {
            VStack(alignment: .leading, spacing: 4) {
                Text(L.t("share_pairing")).font(.subheadline).foregroundStyle(Theme.sub)
                Text(pairing).font(.system(size: 30, weight: .bold, design: .rounded)).monospacedDigit()
            }
        } else {
            ProgressView().tint(Theme.c3)
        }
        if endpoints.isEmpty {
            Text(L.t("lan_network_hint")).font(.footnote).foregroundStyle(Theme.warn)
        } else {
            Text(L.t("lan_qr_hint")).font(.footnote).foregroundStyle(Theme.sub)
            ForEach(endpoints) { endpoint in
                VStack(spacing: 8) {
                    LANQRCode(endpoint: endpoint)
                    Button {
                        UIPasteboard.general.string = endpoint.address
                        app.show(L.t("copied"))
                    } label: {
                        Label(endpoint.address, systemImage: "doc.on.doc").font(.body.monospaced())
                            .foregroundStyle(Theme.c3).frame(minHeight: 44)
                    }
                    .accessibilityHint(L.t("lan_copy"))
                }
                .frame(maxWidth: .infinity)
            }
        }
    }

    @ViewBuilder private func relayAccess(_ live: HostLive.Registration) -> some View {
        // 更换控制码时可能先收到新配对码，不能把它和旧控制码一起显示或发出去。
        if !changingControl, !changingPairing, let codes = live.codes {
            VStack(alignment: .leading, spacing: 4) {
                Text(L.t("share_your_code")).font(.subheadline).foregroundStyle(Theme.sub)
                Text(codes.control).font(.system(size: 42, weight: .heavy, design: .rounded)).monospacedDigit()
                    .foregroundStyle(Theme.gradient)
                Text(L.t("share_pairing")).font(.subheadline).foregroundStyle(Theme.sub)
                Text(codes.pairing).font(.system(size: 30, weight: .bold, design: .rounded)).monospacedDigit()
                    .foregroundStyle(Theme.text)
                Text(L.t("share_pairing_desc")).font(.caption).foregroundStyle(Theme.sub)
            }
            HStack(spacing: 10) {
                Button { pending = Request(action: .copy, snapshot: live) } label: {
                    Label(L.t("copy"), systemImage: "doc.on.doc").frame(maxWidth: .infinity)
                }
                Button { pending = Request(action: .share, snapshot: live) } label: {
                    Label(L.t("share"), systemImage: "square.and.arrow.up").frame(maxWidth: .infinity)
                }
            }
            .buttonStyle(SecondaryButtonStyle())
        } else if live.pairingLocked {
            Label(L.t("share_pairing_locked"), systemImage: "lock.fill").font(.footnote).foregroundStyle(Theme.warn)
        } else {
            ProgressView().tint(Theme.c3)
        }
    }

    private func management(_ live: HostLive.Registration) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Button(L.t("share_pairing_new")) { pending = Request(action: .changePairing, snapshot: live) }
                .disabled(lan && live.pairingCode == nil)
            if !lan {
                Button(L.t("share_new_code")) { pending = Request(action: .changeCode, snapshot: live) }
            }
            if live.pairedCount > 0 {
                Button(L.t("share_forget_paired", live.pairedCount)) { pending = Request(action: .forget, snapshot: live) }
            }
        }
        .font(.subheadline.weight(.semibold))
    }

    private func viewers(_ live: HostLive.Registration) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionTitle(text: L.t("share_viewers"))
            if live.viewers.isEmpty {
                Label(L.t("share_no_viewers"), systemImage: "person.crop.circle.badge.questionmark").foregroundStyle(Theme.sub)
            } else {
                ForEach(live.viewers) { v in
                    HStack(spacing: 12) {
                        DeviceIcon(os: .unknown, size: 40)
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text(v.name.isEmpty ? L.t("unknown_device") : v.name).font(.headline).foregroundStyle(Theme.text)
                                if v.justPaired {
                                    Text(L.t("share_paired_badge")).font(.caption2.weight(.bold)).padding(.horizontal, 6).padding(.vertical, 2)
                                        .background(Theme.c2.opacity(0.3), in: Capsule()).foregroundStyle(Theme.c3)
                                }
                            }
                            Text("\(v.ip) · \(L.t("session_safety", v.safety))").font(.caption).foregroundStyle(Theme.sub)
                        }
                    }
                }
                if !live.token.isEmpty {
                    Button(L.t(lan ? "lan_kick" : "share_kick_relay")) { pending = Request(action: .disconnect, snapshot: live) }
                        .font(.subheadline.weight(.semibold)).foregroundStyle(Theme.bad)
                }
            }
        }
    }

    /// 确认期间可能断线、重新注册或换码，不能把对旧卡片的操作发给新注册。
    private func perform(_ request: Request) {
        let old = request.snapshot
        guard app.settings.sharedServers.contains(server), let host = HostLive.load(), host.isLive,
              let current = host.relays[server], !current.token.isEmpty, current.token == old.token else {
            app.show(L.t("share_changed"))
            return
        }
        if request.action != .disconnect {
            guard lan || current.ready, current.code == old.code, current.pairingCode == old.pairingCode,
                  current.pairingLocked == old.pairingLocked else {
                app.show(L.t("share_changed"))
                return
            }
        }
        func send(_ op: String) -> Bool {
            let command = HostCommand(op: op, server: server, token: old.token)
            let accepted = command.send(in: host.broadcast)
            if !accepted { app.show(L.t("share_changed")) }
            return accepted
        }
        switch request.action {
        case .changeCode:
            changingControl = send("newCode")
        case .changePairing:
            changingPairing = send("newPairingCode")
        case .forget:
            if current.pairedCount > 0 { _ = send("forgetPaired") }
        case .disconnect:
            if !current.viewers.isEmpty { _ = send("kickAll") }
        case .copy, .share:
            guard !changingControl, !changingPairing, let codes = current.codes else { return }
            if request.action == .copy {
                UIPasteboard.general.setItems([["public.utf8-plain-text": codes.control]],
                                              options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(120)])
                app.show(L.t("copied"))
            } else {
                invite = RelayInvite(server: server, codes: codes)
            }
        }
    }
}

/// 系统分享面板可能长时间停留在屏幕上。真正取文本时再校验一次，不预先交出明文。
private final class RelayInvite: NSObject, UIActivityItemSource, Identifiable {
    let server: String
    let codes: RelayCodes

    init(server: String, codes: RelayCodes) {
        self.server = server
        self.codes = codes
    }

    func activityViewControllerPlaceholderItem(_ activityViewController: UIActivityViewController) -> Any { "Airhand" }

    func activityViewController(_ activityViewController: UIActivityViewController,
                                itemForActivityType activityType: UIActivity.ActivityType?) -> Any? {
        guard AppSettings.load().relay(server)?.share == true, let host = HostLive.load(), host.isLive,
              host.relays[server]?.codes == codes else { return nil }
        return L.t("share_code_message", codes.control, codes.pairing, server)
    }
}

private struct InviteSheet: UIViewControllerRepresentable {
    let source: RelayInvite

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [source], applicationActivities: nil)
    }

    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}

/// 系统的“开始直播”按钮（RPSystemBroadcastPickerView）套上自己的样子：只有它能弹出系统的广播选择框
struct BroadcastButton: View {
    let title: String

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 16, style: .continuous).fill(Theme.gradient)
            Label(title, systemImage: "record.circle").font(.headline).foregroundStyle(.white)
            BroadcastPicker().opacity(0.02)
        }
    }
}

private struct BroadcastPicker: UIViewRepresentable {
    final class Picker: RPSystemBroadcastPickerView {
        override func layoutSubviews() {
            super.layoutSubviews()
            for case let b as UIButton in subviews { b.frame = bounds }
        }
    }

    func makeUIView(context: Context) -> RPSystemBroadcastPickerView {
        let v = Picker(frame: .zero)
        v.preferredExtension = (Bundle.main.object(forInfoDictionaryKey: "AirhandBroadcastExtension") as? String) ?? "app.airhand.ios.broadcast"
        v.showsMicrophoneButton = false
        return v
    }

    func updateUIView(_ uiView: RPSystemBroadcastPickerView, context: Context) {}
}
