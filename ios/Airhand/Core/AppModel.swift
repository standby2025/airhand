import Foundation
import Observation
import UIKit

/// 整个应用的状态：设置、我的设备、与服务器的连接、当前的远程会话、本机的共享状态
@Observable
final class AppModel {
    static let shared = AppModel()

    @ObservationIgnored private var readingProfile = false
    var settings: AppSettings {
        didSet {
            guard !readingProfile, settings != oldValue else { return }
            do {
                let snapshot = try HostStore.shared.transaction { state in
                    // The extension can start after the settings form opened.
                    if settings.deviceName != oldValue.deviceName && state.live.isLive {
                        return (state.settings, state.live)
                    }
                    state.apply(settings, replacing: oldValue)
                    return (state.settings, state.live)
                }
                readProfile(snapshot.0, live: snapshot.1)
            } catch {
                readProfile(oldValue, live: hostLive)
                Log.warn("Can't save settings: \(error)")
                show(L.t("settings_save_failed"))
                return
            }
            let hostChanged = oldValue.deviceName != settings.deviceName || oldValue.relays != settings.relays
            if hostChanged || oldValue.lanEnabled != settings.lanEnabled || oldValue.lanPort != settings.lanPort {
                IPC.post(IPC.hostCommand)
            }
            if hostChanged || oldValue.controllerServer != settings.controllerServer {
                updateControllers(from: oldValue)
            }
        }
    }

    let devices: DeviceStore
    let games: GameStore
    /// 检查更新（见 Updater.swift）
    let updater = Updater()
    @ObservationIgnored private var controllers: [String: ControllerClient] = [:]
    @ObservationIgnored private var foreground = false
    /// 远程页选中的连接。已打开的会话各自持有原来的 ControllerClient。
    private(set) var controller: ControllerClient

    /// 当前的远程会话（同一时间一个，和 Android 一样）
    var session: RemoteSession?
    /// 远程画面全屏显示着
    var showingSession = false {
        didSet {
            session?.setHidden(!showingSession)
            // 在这里推出 / 收回远程画面，不能靠 SwiftUI 的 onChange：远程画面是 .fullScreen 弹出的，
            // 下面的 SwiftUI 视图被移出窗口、不再更新，回到首页和断开时 onChange 不会触发。
            // 放到下一轮：session 和 showingSession 都改完了再同步
            DispatchQueue.main.async { [self] in SessionPresenter.sync(self) }
        }
    }
    /// 每台电脑独立的终端连接；terminal 是当前选择的电脑。
    private(set) var terminals: [TerminalSession] = []
    private(set) var terminal: TerminalSession?
    /// 远程终端全屏显示着（和 showingSession 一样在这里推出 / 收回）
    var showingTerminal = false {
        didSet { DispatchQueue.main.async { [self] in TerminalPresenter.sync(self) } }
    }
    /// 只有当前服务器的连接进度才显示在输入框和设备行里。
    var connectingCode: String? {
        guard let session, session.server == controller.address, session.phase.isDialing else { return nil }
        return session.code
    }
    func terminal(onSelectedServer code: String) -> TerminalSession? {
        terminals.first { $0.server == controller.address && $0.code == code }
    }
    var connectError: String?
    /// 外部链接和扫码都只填入地址；用户核对、选好模式再发起连接。
    var lanInput = ""
    let lanAccess = LocalNetworkAccess()
    /// 对方要求配对码：弹出对话框
    var pairingFor: PairingRequest?
    /// 广播扩展的实时状态
    var hostLive: HostLive?
    var toast: Toast?
    var tab: Tab = .connect

    enum Tab: Hashable { case connect, share, settings }

    struct PairingRequest: Identifiable {
        var server: String
        var code: String
        var problem: Problem
        /// 输入配对码后沿用原会话的模式，不读可能已变化的首页选项。
        var mode: SessionMode
        var id: String { deviceKey(server, code) + problem.kind + "/" + mode.kind }
    }

    struct Toast: Equatable, Identifiable {
        var text: String
        var action: String? = nil
        var id = UUID()
        static func == (a: Toast, b: Toast) -> Bool { a.id == b.id }
    }

    @ObservationIgnored var toastAction: (() -> Void)?
    @ObservationIgnored private var phaseWatch: Timer?

    private init() {
        let initial = (try? HostStore.shared.initialSettings()) ?? AppSettings(seed: "")
        settings = initial
        devices = DeviceStore()
        games = GameStore()
        controller = Self.makeController(initial.controllerServer)
        controllers[controller.address] = controller
        hostLive = HostLive.load()
        devices.onChange = { [weak self] list in
            guard let self, self.foreground else { return }
            self.controller.watchDevices(list)
        }
        IPC.observe(IPC.hostLive) { [weak self] in self?.refreshHost() }
        // 扩展被系统停掉时来不及说：隔一会儿看一下状态是不是太旧了
        Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            self?.devices.retrySave()
            self?.refreshHost()
        }
    }

    /// 扩展只能新增该地址的首次信任记录，不回写 App 的选择、名称或其它设置。
    private func readProfile(_ profile: AppSettings, live: HostLive?) {
        if profile != settings {
            readingProfile = true
            settings = profile
            readingProfile = false
        }
        let current = live?.isLive == true ? live : nil
        if current != hostLive { hostLive = current }
    }

    private func refreshHost() {
        guard let snapshot = try? HostStore.shared.transaction({ ($0.settings, $0.live) }) else { return }
        var next = settings
        for row in snapshot.0.relays {
            if let fp = row.remembered { next.learnTrust(row.server, fp: fp) }
        }
        readProfile(next, live: snapshot.1)
    }

    private static func makeController(_ address: String) -> ControllerClient {
        ControllerClient(address: address, settings: AppSettings.load, learnTrust: { server, fp in
            let accepted = try? HostStore.shared.transaction { $0.learnTrust(server, fp: fp) }
            let app = AppModel.shared
            app.refreshHost()
            if accepted != true {
                // 扩展已经记下了不同的证书，不能保留本次未按该证书验证的连接。
                app.updateControllers(from: app.settings, invalidating: server)
            }
        })
    }

    func setForeground(_ active: Bool) {
        foreground = active
        if active { refreshHost() }
        controller.setForeground(active)
        controller.watchDevices(active ? devices.list : [])
    }

    func serverInUse(_ address: String) -> Bool {
        guard let server = Relay.canonicalAddress(address) else { return false }
        return (sharing && (hostLive?.relays[server] != nil || settings.relay(server)?.share == true))
            || session?.server == server || terminals.contains { $0.server == server }
    }

    private func updateControllers(from old: AppSettings, invalidating: String? = nil) {
        for (address, client) in controllers {
            if address != invalidating, old.deviceName == settings.deviceName,
               address == LANEndpoint.server || old.relay(address)?.needsRestart(settings.relay(address)) == false { continue }
            if session?.server == address { closeSession() }
            for t in terminals where t.server == address { closeTerminal(t) }
            controllers[address] = nil
            client.dispose()
        }
        let address = settings.controllerServer
        let next = controllers[address] ?? Self.makeController(address)
        guard controller !== next else { return }
        controllers[address] = next
        controller.watchDevices([])
        controller.setForeground(false, stopIdle: address == LANEndpoint.server)
        controller = next
        connectError = nil
        pairingFor = nil
        if foreground {
            controller.setForeground(true)
            controller.watchDevices(devices.list)
        }
    }

    static func deviceName(_ s: AppSettings) -> String {
        let n = s.deviceName.trimmingCharacters(in: .whitespaces)
        return n.isEmpty ? UIDevice.current.name : n
    }

    static var osName: String {
        let d = UIDevice.current
        let name = d.userInterfaceIdiom == .pad ? "iPadOS" : "iOS"
        return "\(name) \(d.systemVersion)"
    }

    /// 完整的版本号（`0.4.1-rc.4`）：Info.plist 的 AirhandVersion（发布时 set-version.mjs 写进 project.yml）；
    /// 没有的话用 CFBundleShortVersionString（只能是 X.Y.Z）
    static var version: String {
        if let full = Bundle.main.object(forInfoDictionaryKey: "AirhandVersion") as? String, !full.isEmpty, !full.hasPrefix("$(") {
            return full
        }
        return (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String) ?? "0"
    }

    func show(_ text: String, action: String? = nil, _ f: (() -> Void)? = nil) {
        toastAction = f
        toast = Toast(text: text, action: action)
    }

    // ───────────────────────────── 远程会话 ─────────────────────────────

    /// 连接一台设备（首页输入的控制码、我的设备、配对码对话框）。连接过程留在首页，连上了才进入远程画面
    func connect(code: String, pairing: String? = nil, forgetKey: Bool = false, mode: SessionMode? = nil) {
        guard !controller.address.isEmpty else { connectError = L.t("server_not_set"); return }
        if controller.address == LANEndpoint.server {
            guard let endpoint = LANEndpoint(code), endpoint.address == code else { connectError = L.t("lan_invalid"); return }
            lanAccess.request(to: endpoint)
        } else if Code.parse(code) != code {
            connectError = L.t("problem_invalid_code")
            return
        }
        let mode = mode ?? (settings.codeMode == .viewOnly ? .viewOnly : .desktop)
        if mode == .terminal { openTerminal(code: code, pairing: pairing); return }
        if let s = session {
            if s.server == controller.address, s.code == code, s.mode == mode, pairing == nil, s.phase.isActive {
                if s.phase == .live { showingSession = true }
                return
            }
            s.close()
            session = nil
        }
        let s = RemoteSession(app: self, code: code, forgetKey: forgetKey, pairing: pairing, mode: mode)
        session = s
        connectError = nil
        s.onPhase = { [weak self, weak s] phase in
            guard let self, let s, self.session === s else { return }
            self.onPhase(s, phase)
        }
        s.start()
    }

    private func onPhase(_ s: RemoteSession, _ phase: RemoteSession.Phase) {
        switch phase {
        case .live:
            if s.server == controller.address { showingSession = true }
        case .failed(let p):
            session = nil
            showingSession = false
            guard s.server == controller.address else { return }
            if p.needsPairing {
                pairingFor = PairingRequest(server: s.server, code: s.code, problem: p, mode: s.mode)
            } else {
                connectError = Messages.problem(p)
            }
        case .ended(let p):
            if !showingSession {
                session = nil
                if s.server == controller.address { connectError = Messages.problem(p) }
            }
        case .closed:
            if session === s { session = nil }
        default: break
        }
    }

    /// 关掉当前会话（断开、取消等待）
    func closeSession() {
        session?.close()
        session = nil
        showingSession = false
    }

    // ───────────────────────────── 远程终端 ─────────────────────────────

    func showTerminal(_ t: TerminalSession) {
        guard terminals.contains(where: { $0 === t }) else { return }
        terminal = t
        t.presented = true
        showingTerminal = true
    }

    private func openTerminal(code: String, pairing: String? = nil) {
        guard !controller.address.isEmpty else { connectError = L.t("server_not_set"); return }
        if let t = terminal(onSelectedServer: code) {
            if pairing == nil, t.phase.isActive {
                if t.phase == .live || t.presented { showTerminal(t) }
                return
            }
            closeTerminal(t)
        }
        let s = TerminalSession(app: self, code: code, pairing: pairing)
        terminals.append(s)
        terminal = s
        connectError = nil
        s.onPhase = { [weak self, weak s] phase in
            guard let self, let s, self.terminals.contains(where: { $0 === s }) else { return }
            self.onTerminalPhase(s, phase)
        }
        s.start()
    }

    private func onTerminalPhase(_ s: TerminalSession, _ phase: RemoteSession.Phase) {
        switch phase {
        case .live:
            if terminal === s, !s.presented, s.server == controller.address { showTerminal(s) }
        case .failed(let p):
            closeTerminal(s)
            guard s.server == controller.address else { return }
            if p.needsPairing {
                pairingFor = PairingRequest(server: s.server, code: s.code, problem: p, mode: .terminal)
            } else {
                connectError = Messages.problem(p)
            }
        case .ended(let p):
            if !showingTerminal || terminal !== s {
                closeTerminal(s)
                if s.server == controller.address { connectError = Messages.problem(p) }
            }
        case .closed:
            closeTerminal(s)
        default: break
        }
    }

    /// 结束这台电脑上的所有标签，不影响其它电脑。
    func closeTerminal(_ t: TerminalSession) {
        terminals.removeAll { $0 === t }
        t.close()
        if terminal === t {
            terminal = nil
            showingTerminal = false
        }
    }

    func closeTerminals() {
        for t in terminals { closeTerminal(t) }
    }

    func prepareLAN(_ endpoint: LANEndpoint) {
        tab = .connect
        settings.useLAN = true
        lanInput = endpoint.address
        connectError = nil
    }

    /// 局域网只预填地址。原来的 `airhand://connect/123456?pairing=654321` 仍使用中转。
    func open(_ url: URL) {
        if let endpoint = LANEndpoint.opened(url) {
            prepareLAN(endpoint)
            return
        }
        guard url.scheme == "airhand", url.host == "connect" || url.host == "c" else { return }
        let code = Code.parse(url.lastPathComponent) ?? Code.find(url.absoluteString)
        guard let code else { return }
        let pairing = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "pairing" }?.value
            .flatMap { $0.count == 6 && $0.allSatisfy(\.isNumber) ? $0 : nil }
        tab = .connect
        guard !settings.relays.isEmpty else { show(L.t("server_not_set")); return }
        settings.useLAN = false
        connect(code: code, pairing: pairing)
    }

    // ───────────────────────────── 共享本机 ─────────────────────────────

    var sharing: Bool { hostLive?.isLive == true }
    var canRenameDevice: Bool { !sharing && session == nil && terminals.isEmpty }

    /// 开关只修改期望的注册集合，从不在 App 里启动共享。
    func setSharing(_ server: String, enabled: Bool, broadcast: String?, token: String?, lanPort: Int? = nil) {
        guard let saved = try? HostStore.shared.transaction({ state -> (AppSettings, HostLive)? in
            guard state.setSharing(server, enabled: enabled, broadcast: broadcast, token: token, lanPort: lanPort) else { return nil }
            return (state.settings, state.live)
        }) else {
            refreshHost()
            show(L.t("share_changed"))
            return
        }
        readProfile(saved.0, live: saved.1)
        IPC.post(IPC.hostCommand)
    }

    func newHostCode(_ server: String) { changeHost("newCode", server: server) }
    func forgetPaired(_ server: String) { changeHost("forgetPaired", server: server) }

    private func changeHost(_ op: String, server: String) {
        guard let address = server == LANEndpoint.server ? server : settings.relay(server)?.server,
              let offline = try? HostStore.shared.transaction({ state -> Bool in
                  // 在线操作由共享页带着确认时的 token 发送，这里只允许重置离线凭证。
                  guard !state.live.isLive || state.live.relays[address] == nil else { return false }
                  return state.changeCodeOrPairing(op, server: address)
              }), offline else {
            show(L.t("share_changed"))
            return
        }
        IPC.post(IPC.hostCommand)
        if op == "newCode" { show(L.t("settings_code_reset")) }
    }
}
