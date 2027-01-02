import Foundation
import Observation
import UIKit

extension AppSettings {
    /// 在 `lan` 模式下不取中转证书，也不要求用户配置过中转。
    func controllerConfig(address: String, identity: String, name: String, os: String) -> JSON? {
        let relay = self.relay(address)
        guard address == LANEndpoint.server || relay?.server == address else { return nil }
        return ["server": address, "fingerprint": relay?.fingerprint ?? "", "trust": relay?.trustJson ?? NSNull(),
                "name": name, "os": os, "identity": identity]
    }
}

/// 控制端与中转服务器的连接（Rust 的 `ControllerService`）：应用在前台、或者有会话时保持连接，
/// 掉线后 Rust 那边自动重连。应用退到后台、也没有会话一段时间后断开，省电。
@Observable
final class ControllerClient {
    let address: String
    private(set) var server: ServerState = .connecting
    private(set) var deviceWatch: DeviceWatch
    /// 设置不完整（没有服务器地址）等启动失败的原因
    private(set) var startError: String?

    @ObservationIgnored private let lock = NSLock()
    @ObservationIgnored private var _handle: Int64 = 0
    @ObservationIgnored private var foreground = false
    @ObservationIgnored private var disposed = false
    @ObservationIgnored private var sessions: [SessionConnection] = []
    @ObservationIgnored private var stopWork: DispatchWorkItem?
    @ObservationIgnored private let settings: () -> AppSettings
    @ObservationIgnored private let learnTrust: (String, String) -> Void

    init(address: String, settings: @escaping () -> AppSettings, learnTrust: @escaping (String, String) -> Void) {
        self.address = address
        deviceWatch = DeviceWatch(server: address)
        self.settings = settings
        self.learnTrust = learnTrust
    }

    /// 当前的句柄，没有连接（例如设置不对）时为 0
    var handle: Int64 { lock.lock(); defer { lock.unlock() }; return _handle }

    /// 当前的服务器状态（任意线程）
    @ObservationIgnored private var _state: ServerState = .connecting

    /// 在主队列按顺序更新 Rust 本地订阅；不等网络，快照从事件队列返回。
    func watchDevices(_ devices: [SavedDevice]) {
        sendWatch(deviceWatch.replace(devices))
    }

    private func sendWatch(_ command: JSON?) {
        guard let command else { return }
        let h = handle
        if h != 0 { _ = Native.ctlCall(h, Json.string(command)) }
    }

    func setForeground(_ fg: Bool, stopIdle: Bool = false) {
        lock.lock()
        foreground = fg
        lock.unlock()
        if fg {
            stopWork?.cancel()
            if !address.isEmpty { start() }
        } else if stopIdle {
            // 进入局域网模式不再维持空闲的中转连接。已经打开的会话仍持有自己的连接。
            stopWork?.cancel()
            stop()
        } else {
            scheduleStop()
        }
    }

    /// 会话开始用这条连接（会话结束时 release）
    func acquire(_ session: SessionConnection) {
        lock.lock(); sessions.append(session); lock.unlock()
        DispatchQueue.main.async { self.stopWork?.cancel() }
        start()
        lock.lock()
        session.relay(_handle, _state)
        lock.unlock()
    }

    func release(_ session: SessionConnection) {
        lock.lock(); sessions.removeAll { $0 === session }; lock.unlock()
        DispatchQueue.main.async { self.scheduleStop() }
    }

    /// 被删除或改过信任设置的连接不能再让旧会话启动。
    func dispose() {
        lock.lock(); disposed = true; lock.unlock()
        stopWork?.cancel()
        stop()
    }

    private func scheduleStop() {
        lock.lock(); let idle = !foreground && sessions.isEmpty; lock.unlock()
        guard idle else { return }
        stopWork?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.stop() }
        stopWork = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 60, execute: w)
    }

    private func start() {
        lock.lock()
        if disposed || _handle != 0 { lock.unlock(); return }
        let s = settings()
        do {
            guard let cfg = s.controllerConfig(address: address, identity: try IdentityStore.controllerKey(),
                                               name: AppModel.deviceName(s), os: AppModel.osName) else {
                lock.unlock()
                setState(.disconnected(Problem(kind: "failed", detail: L.t("server_not_set"))), error: L.t("server_not_set"))
                return
            }
            let h = try Native.ctlStart(Json.string(cfg))
            _handle = h
            _state = .connecting
            lock.unlock()
            setState(.connecting, error: nil, handle: h)
            let t = Thread { [weak self] in self?.pump(h) }
            t.name = "airhand-ctl-events"
            t.start()
        } catch {
            lock.unlock()
            Log.warn("can't start the controller: \(error)")
            setState(.disconnected(Problem(kind: "failed", detail: "\(error)")), error: "\(error)")
        }
    }

    private func stop() {
        lock.lock()
        guard disposed || (!foreground && sessions.isEmpty) else { lock.unlock(); return }
        let h = _handle
        _handle = 0
        _state = .connecting
        sessions.forEach { $0.relay(0, .connecting) }
        lock.unlock()
        if h != 0 {
            DispatchQueue.global().async { Native.ctlStop(h) }
        }
        DispatchQueue.main.async {
            guard self.handle == 0 else { return }
            self.server = .connecting
            _ = self.deviceWatch.setConnected(false)
        }
    }

    private func setState(_ s: ServerState, error: String?, handle h: Int64 = 0) {
        lock.lock()
        guard _handle == h else { lock.unlock(); return }
        _state = s
        sessions.forEach { $0.relay(h, s) }
        lock.unlock()
        DispatchQueue.main.async {
            guard self.handle == h else { return }
            self.server = s
            self.startError = error
            self.sendWatch(self.deviceWatch.setConnected(s.isConnected))
        }
    }

    private func pump(_ h: Int64) {
        while handle == h {
            guard let text = Native.ctlPollEvent(h, 500), let e = Json.parse(text) else { continue }
            switch e.str("type") {
            case "server":
                setState(ServerState.parse(e.obj("state")), error: nil, handle: h)
            case "devicePresence":
                DispatchQueue.main.async {
                    guard self.handle == h else { return }
                    self.deviceWatch.apply(e)
                }
            case "hostOnline":
                let code = String(e.int("code") ?? 0)
                lock.lock()
                if _handle == h { sessions.forEach { $0.hostOnline(code) } }
                lock.unlock()
            case "serverTrust":
                if address != LANEndpoint.server, e.str("server") == address, let fp = e.str("fp") {
                    // 和扩展的首次信任冲突时先撤销句柄，不让后续 connected 唤醒等待中的会话。
                    DispatchQueue.main.sync {
                        if self.handle == h { self.learnTrust(self.address, fp) }
                    }
                }
            default: break
            }
        }
    }
}
