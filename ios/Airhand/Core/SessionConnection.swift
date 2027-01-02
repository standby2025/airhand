import Foundation

struct SessionFailure: Equatable {
    let reason: Problem
    let recovery: Commands.Recovery

    static func failed(_ error: JSON?) -> Self {
        Self(reason: Problem.parse(error), recovery: Commands.recovery(error))
    }

    static func closed(_ event: JSON) -> Self {
        let plan = Commands.recovery(event)
        return Self(reason: Problem.parse(event.obj("reason")), recovery: plan == .whenOnline ? .stop : plan)
    }

    /// 本地句柄或会话队列已消失，收不到 Rust 的 closed 事件。
    static func bridgeLost(_ reason: Problem) -> Self {
        Self(reason: reason, recovery: .after(delayMs: 1_000, failures: 0))
    }
}

/// 桌面和终端共用的连接线程逻辑。只在等通知时持锁，调用 Rust 和更新界面时不持锁。
final class SessionConnection {
    private let code: String
    private let call: (Int64, JSON) -> JSON
    private let changed = NSCondition()
    private var server: ServerState = .connecting
    private var handle: Int64 = 0
    private var notified = false
    private var cancelled = false
    private var active: (Int64, UInt32)?

    init(code: String, call: @escaping (Int64, JSON) -> JSON = { h, cmd in
        Json.parse(Native.ctlCall(h, Json.string(cmd))) ?? ["err": ["kind": "failed", "detail": "bad reply"]]
    }) {
        self.code = code
        self.call = call
    }

    var closed: Bool {
        changed.lock()
        defer { changed.unlock() }
        return cancelled
    }

    /// 每次换中转连接都要重新登记等待，即使其间的断线发生在 connect 返回之前。
    func relay(_ handle: Int64, _ state: ServerState) {
        changed.lock()
        self.handle = handle
        server = state
        notifyWaiter()
        changed.unlock()
    }

    func hostOnline(_ target: String) {
        if target == code { retryNow() }
    }

    func retryNow() {
        changed.lock()
        notifyWaiter()
        changed.unlock()
    }

    func cancel() {
        changed.lock()
        cancelled = true
        notifyWaiter()
        let grant = takeGrantLocked()
        changed.unlock()
        if let (h, sid) = grant {
            DispatchQueue.global().async { _ = self.call(h, Commands.disconnect(sid)) }
        }
    }

    /// 取消可能发生在 connect 返回和界面拿到 sid 之间。每次授权只断开一次。
    private func takeGrantLocked() -> (Int64, UInt32)? {
        defer { active = nil }
        return active
    }

    private func notifyWaiter() {
        notified = true
        changed.broadcast()
    }

    /// 读取就绪的句柄和清掉上一次的通知必须是同一个操作；之后的通知留给这次 connect。
    private func awaitRelay(_ keepWaiting: Bool) -> (Int64, Problem?) {
        changed.lock()
        defer { changed.unlock() }
        let deadline = Date().addingTimeInterval(12)
        while !cancelled {
            if server.isConnected, handle != 0 {
                notified = false
                return (handle, nil)
            }
            var reason: Problem?
            if case .disconnected(let p) = server {
                if ["incompatible", "certMismatch", "failed"].contains(p.kind) { return (0, p) }
                reason = p
            }
            if handle == 0 { return (0, reason ?? Problem(kind: "notConnected")) }
            if keepWaiting {
                changed.wait()
            } else if deadline.timeIntervalSinceNow <= 0 {
                return (0, reason ?? Problem(kind: "serverTimeout"))
            } else {
                _ = changed.wait(until: deadline)
            }
        }
        return (0, nil)
    }

    /// 上线通知不能缩短 Rust 要求的退避；等上线则没有定时器。
    private func awaitOnline() {
        changed.lock()
        while !cancelled && !notified { changed.wait() }
        changed.unlock()
    }

    private func awaitDelay(_ ms: Int) {
        let deadline = Date().addingTimeInterval(Double(ms) / 1_000)
        changed.lock()
        while !cancelled && deadline.timeIntervalSinceNow > 0 { _ = changed.wait(until: deadline) }
        changed.unlock()
    }

    func run(pairing: String?, phase: (RemoteSession.Phase) -> Void,
             command: (String?, Int, Bool) -> JSON, session: (Int64, JSON, UInt32) -> SessionFailure?) {
        var nextPairing = pairing
        var failures = 0
        var established = false
        var waitingForHost = false
        while !closed {
            // 换中转连接只需重新登记等待，不重新套用首次打开的超时。
            let (h, problem) = awaitRelay(established || waitingForHost)
            guard !closed else { return }
            if let problem { phase(.failed(problem)); return }
            let cmd = command(nextPairing, failures, established)
            nextPairing = nil
            guard !closed else { return }
            let reply = call(h, cmd)
            let end: SessionFailure
            if let ok = reply.obj("ok"), let id = ok.int("sid"), let sid = UInt32(exactly: id) {
                // 即使在 Hello 到达前断线，下一次也是自动重连，不允许绕过撤销。
                established = true
                changed.lock()
                active = (h, sid)
                changed.unlock()
                defer {
                    changed.lock()
                    let grant = takeGrantLocked()
                    changed.unlock()
                    if let (handle, id) = grant { _ = call(handle, Commands.disconnect(id)) }
                }
                guard !closed, let result = session(h, ok, sid) else { return }
                end = result
            } else {
                end = .failed(reply.obj("err"))
            }
            guard !closed else { return }
            switch end.recovery {
            case .stop:
                phase(established ? .ended(end.reason) : .failed(end.reason))
                return
            case .whenOnline:
                waitingForHost = true
                failures = 0
                phase(.waitingHost(end.reason))
                awaitOnline()
            case .after(let ms, let count):
                failures = count
                phase(established ? .reconnecting(end.reason) : .connecting)
                awaitDelay(ms)
            }
        }
    }
}
