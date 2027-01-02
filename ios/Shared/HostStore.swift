import Foundation

/// App 和广播扩展都通过这一个临界区读改写。配置只由 App 修改；扩展记下的证书和
/// 被控端凭证不在配置里。实时状态和命令同存，新的广播不会继承上一次的命令。
struct HostStore {
    static let shared = HostStore()
    let settingsFile: String
    let profilesFile: String
    let liveFile: String

    init(prefix: String = "") {
        settingsFile = prefix + "settings.json"
        profilesFile = prefix + "host-profiles.json"
        liveFile = prefix + "host-live.json"
    }

    func transaction<T>(_ body: (inout HostState) throws -> T) throws -> T {
        try SharedStore.locked {
            let app = try SharedStore.existing(settingsFile, as: AppSettings.self) ?? AppSettings()
            let profiles = try SharedStore.existing(profilesFile, as: [String: HostProfile].self) ?? [:]
            // 实时状态丢失时撤销注册，不让一份损坏的心跳阻止 App 编辑配置或下次用户发起广播。
            let live: HostLive
            do {
                live = try SharedStore.existing(liveFile, as: HostLive.self) ?? HostLive()
            } catch is DecodingError {
                live = HostLive()
            }
            var state = HostState(app: app, profiles: profiles, live: live)
            for relay in app.relays {
                if let fp = state.profiles[relay.server]?.trust {
                    guard !fp.isEmpty, Relay.normalizeFp(fp) == fp, relay.verified == nil || relay.verified == fp else {
                        throw CocoaError(.fileReadCorruptFile)
                    }
                }
            }
            let result = try body(&state)
            if state.live != live { try SharedStore.put(liveFile, state.live) }
            if state.profiles != profiles { try SharedStore.put(profilesFile, state.profiles) }
            if state.app != app { try SharedStore.put(settingsFile, state.app) }
            return result
        }
    }

    /// 不能把首次启动时的种子留到下次更新才决定。只有 App 首次启动调用。
    func initialSettings() throws -> AppSettings {
        try SharedStore.locked {
            if try SharedStore.existing(settingsFile, as: AppSettings.self) == nil {
                try SharedStore.put(settingsFile, AppSettings())
            }
        }
        return try transaction { $0.settings }
    }
}

struct SavedHostCode: Codable, Equatable {
    var code: Int
    var secret: String

    static func load(_ server: String) -> SavedHostCode? {
        try? HostStore.shared.transaction { $0.profiles[server]?.reclaim }
    }
}

/// Rust 的 PairingState，锁定状态和配对过的设备都跟随地址保存。
struct PairingFile: Codable, Equatable {
    struct Paired: Codable, Equatable {
        var key: String
        var name: String
        var since: Int64
    }

    var code: String
    var locked: Bool
    var paired: [Paired]

    var json: JSON {
        let list: [JSON] = paired.map { ["key": $0.key, "name": $0.name, "since": $0.since] }
        return ["code": code, "locked": locked, "paired": list]
    }

    /// 当前注册还要等 Rust 回报新码；若在此之前换端口、停止或扩展被杀，下次用这个新码。
    /// 系统随机数生成器产生 6 位十进制数；仅重置错误次数，不删除已经配对的公钥。
    mutating func rotateForRestart() {
        let old = code
        repeat { code = String(format: "%06d", Int32.random(in: 0..<1_000_000)) } while code == old
        locked = false
    }

    static func pairedCount(_ server: String) -> Int {
        (try? HostStore.shared.transaction { $0.profiles[server]?.pairing?.paired.count }) ?? 0
    }
}

struct HostProfile: Codable, Equatable {
    var identity: String?
    var reclaim: SavedHostCode?
    var pairing: PairingFile?
    /// 控制端和扩展同时首次连接时，先验证、保存的证书为准。
    var trust: String?

    func json(_ relay: Relay, token: String) -> JSON {
        var row: JSON = ["server": relay.server, "token": token, "fingerprint": relay.fingerprint,
                         "trust": relay.trustJson, "identity": NSNull(),
                         "reclaim": NSNull(), "pairing": NSNull()]
        if let identity { row["identity"] = identity }
        if let reclaim, relay.verified != nil { row["reclaim"] = ["code": reclaim.code, "secret": reclaim.secret] }
        if let pairing { row["pairing"] = pairing.json }
        return row
    }
}

struct HostLive: Codable, Equatable {
    struct Viewer: Codable, Equatable, Identifiable {
        var id: String
        var key: String
        var name: String
        var ip: String
        var safety: String
        var justPaired: Bool
    }

    struct Registration: Codable, Equatable {
        var token: String
        var server = "connecting"
        var serverProblem: String?
        var code: Int?
        /// 地址仅属于这一次直播，不存入凭证，也不能在下次直播开始前显示。
        var addresses: [String]?
        var pairingCode: String?
        var pairingLocked = false
        var pairedCount = 0
        var viewers: [Viewer] = []
        /// 等 Rust 确认期间，不能让同一个 token 上排队的旧事件恢复用户刚撤销的授权。
        var resettingCode = false
        var forgettingPaired = false
        var revokedPairingCode: String?
    }

    var running = false
    var updated: Double = 0
    var broadcast = ""
    var relays: [String: Registration] = [:]
    var watching = false
    var audioActive = false
    var audioFailure: String?
    var commands: [HostCommand] = []

    var viewers: [Viewer] { relays.keys.sorted().flatMap { relays[$0]?.viewers ?? [] } }
    var tokens: [String: String] { relays.mapValues(\.token) }
    var isLive: Bool { running && (0.0..<6.0).contains(Date().timeIntervalSince1970 - updated) }

    static func load() -> HostLive? {
        let live = try? SharedStore.locked {
            try SharedStore.existing(HostStore.shared.liveFile, as: HostLive.self)
        }
        // 扩展可能被系统直接杀掉。让 App 的定时刷新也能观察到超时。
        return live?.isLive == true ? live : nil
    }
}

struct HostCommand: Codable, Equatable {
    let op: String
    var server: String?
    var token: String?

    /// 不允许缺少地址的局部命令变成全局命令，也不能把排队中的命令交给新一代注册。
    func valid(for live: HostLive) -> Bool {
        guard live.running else { return false }
        if let server, let token {
            if server == LANEndpoint.server && op == "newCode" { return false }
            return ["newCode", "newPairingCode", "forgetPaired", "kickAll"].contains(op)
                && !token.isEmpty && live.relays[server]?.token == token
        }
        return server == nil && token == nil && (op == "kickAll" || op == "stop")
    }

    /// 确认框打开后扩展可能已经重启。入队时核对原来的广播和注册，不要重新取当前 token。
    @discardableResult
    func send(in broadcast: String) -> Bool {
        guard (try? HostStore.shared.transaction({ $0.enqueue(self, broadcast: broadcast) })) == true else { return false }
        IPC.post(IPC.hostCommand)
        return true
    }
}

struct HostState {
    private(set) var app: AppSettings
    private(set) var profiles: [String: HostProfile]
    var live: HostLive

    init(app: AppSettings, profiles: [String: HostProfile] = [:], live: HostLive = HostLive()) {
        self.app = app
        // 已移除或损坏的条目不能在以后重新添加同一地址时带回旧凭证。
        // 关掉局域网监听不等于忘掉它的身份、锁定状态和配对。
        let configured = Set(app.relays.map(\.server)).union([LANEndpoint.server])
        self.profiles = profiles.filter { configured.contains($0.key) }
        self.live = live
    }

    var settings: AppSettings {
        var s = app
        for (server, profile) in profiles {
            if let fp = profile.trust { s.learnTrust(server, fp: fp) }
        }
        return s
    }

    /// 界面认为广播已经结束，离线操作没有得到“立即共享”的授权。即使扩展只是被挂起，
    /// 也要在同一把锁下取消旧广播，让它恢复后无法用新的配置更新监听或写回旧事件。
    private mutating func invalidateExpiredBroadcast() {
        if live.running && !live.isLive { live = HostLive() }
    }

    /// 只有 App 提交设置。先在锁内撤销旧 token，哪怕开关快速关了又开、通知合并了，
    /// 旧事件也不能恢复旧注册、写回已删除的密钥，或重用另一个地址的凭证。
    mutating func apply(_ edited: AppSettings, replacing previous: AppSettings) {
        invalidateExpiredBroadcast()
        var next = edited
        let current = settings
        if current.lanEnabled != next.lanEnabled || current.lanPort != next.lanPort {
            live.relays[LANEndpoint.server] = nil
            live.commands.removeAll { $0.server == LANEndpoint.server }
        }
        for old in current.relays {
            let server = old.server
            // App 上一次读取之后扩展才记住的证书，不能因为改了别的设置丢掉。
            if previous.relay(server)?.verified == nil, let fp = old.remembered {
                next.learnTrust(server, fp: fp)
            }
            let new = next.relay(server)
            if old.share != new?.share || old.needsRestart(new) {
                live.relays[server] = nil
                live.commands.removeAll { $0.server == server }
            }
            if new == nil || (old.verified != nil && new?.verified == nil) {
                profiles[server] = nil
            } else if let pin = new?.fingerprint, !pin.isEmpty {
                // 显式更新同一地址的证书不等于忘掉这台服务器的控制码和配对。
                profiles[server]?.trust = pin
            }
        }
        // remembered 是合并给界面的字段。磁盘上只保留一份 TOFU，扩展无需改写设置。
        for i in next.relays.indices {
            let relay = next.relays[i]
            if let fp = relay.remembered {
                profiles[relay.server, default: HostProfile()].trust = fp
                next.relays[i].remembered = nil
            }
        }
        app = next
        if live.running, next.sharedServers.isEmpty, !live.commands.contains(where: { $0.op == "stop" }) {
            live.commands.append(HostCommand(op: "stop"))
        }
    }

    /// 两端先后收到不同的首次证书时必须拒绝后者，而不是覆盖已保存的那一份。
    mutating func learnTrust(_ server: String, fp: String) -> Bool {
        guard let relay = app.relay(server), relay.server == server,
              let learned = Relay.normalizeFp(fp), !learned.isEmpty else { return false }
        if let expected = relay.verified ?? profiles[server]?.trust { return expected == learned }
        profiles[server, default: HostProfile()].trust = learned
        return true
    }

    /// 确认“下次共享”时不能恰好把屏幕加到一个刚开始的广播上。
    mutating func setSharing(_ server: String, enabled: Bool, broadcast: String?, token: String?, lanPort: Int? = nil) -> Bool {
        let current = live.isLive ? live : nil
        let old = settings
        guard current?.broadcast == broadcast, current?.relays[server]?.token == token else { return false }
        var next = old
        if server == LANEndpoint.server {
            let port = lanPort ?? old.lanPort
            guard (1...65535).contains(port), old.lanEnabled != enabled || old.lanPort != port else { return false }
            next.lanEnabled = enabled
            next.lanPort = port
        } else {
            guard lanPort == nil, let relay = old.relay(server), relay.server == server, relay.share != enabled else { return false }
            next.setSharing(server, enabled: enabled)
        }
        apply(next, replacing: old)
        return true
    }

    mutating func enqueue(_ op: String, server: String?) -> Bool {
        let command = HostCommand(op: op, server: server, token: server.flatMap { live.relays[$0]?.token })
        return enqueue(command, broadcast: live.broadcast)
    }

    mutating func enqueue(_ command: HostCommand, broadcast: String) -> Bool {
        guard live.broadcast == broadcast, live.isLive, command.valid(for: live) else { return false }
        if let server = command.server, command.op == "newCode" || command.op == "forgetPaired" {
            revoke(command.op, server: server)
        }
        if command.op == "newPairingCode", let server = command.server, server == LANEndpoint.server {
            guard let current = live.relays[server]?.pairingCode, var saved = profiles[server]?.pairing,
                  current == saved.code else { return false }
            saved.rotateForRestart()
            profiles[server]?.pairing = saved
            live.relays[server]?.revokedPairingCode = current
            live.relays[server]?.pairingCode = nil
        }
        live.commands.append(command)
        return true
    }

    /// 和判断在线状态在同一次事务中完成，广播启动/暂停时也不会把离线重置写到别的注册。
    mutating func changeCodeOrPairing(_ op: String, server: String) -> Bool {
        guard (server == LANEndpoint.server && op == "forgetPaired")
                || (app.relay(server)?.server == server && (op == "newCode" || op == "forgetPaired")) else { return false }
        if enqueue(op, server: server) { return false }
        invalidateExpiredBroadcast()
        live.relays[server] = nil
        revoke(op, server: server)
        return true
    }

    /// 先撤销磁盘上的授权。即便用户随即停止广播、扩展来不及处理命令，重启也不会复用。
    private mutating func revoke(_ op: String, server: String) {
        if op == "newCode" {
            profiles[server]?.reclaim = nil
            profiles[server]?.pairing = nil
            live.relays[server]?.resettingCode = true
            live.relays[server]?.code = nil
            live.relays[server]?.pairingCode = nil
        } else {
            profiles[server]?.pairing?.paired = []
        }
        live.relays[server]?.forgettingPaired = true
        live.relays[server]?.pairedCount = 0
    }
}

// MARK: - 广播扩展

extension HostState {
    /// 一次通知可以对应任意多次操作。只在持锁的事务中取走队列，绝不按 op 去重。
    mutating func takeCommands() -> [HostCommand] {
        let commands = live.commands
        live.commands.removeAll()
        return commands.filter { $0.valid(for: live) }
    }

    /// 只由正在运行的广播调用。保留没变的注册及其观看者；新注册从该地址的私有记录恢复。
    mutating func reconcile() {
        guard live.running else { return }
        let addresses = Set(app.sharedServers)
        live.relays = live.relays.filter { addresses.contains($0.key) }
        for address in addresses where live.relays[address] == nil {
            let saved = profiles[address]
            live.relays[address] = HostLive.Registration(
                token: UUID().uuidString, code: address == LANEndpoint.server ? nil : saved?.reclaim?.code,
                pairingCode: saved?.pairing?.code,
                pairingLocked: saved?.pairing?.locked ?? false, pairedCount: saved?.pairing?.paired.count ?? 0
            )
        }
    }

    func registrations() throws -> [JSON] {
        let config = settings
        return try config.sharedServers.map { server -> JSON in
            let saved = profiles[server] ?? HostProfile()
            guard let token = live.relays[server]?.token, !token.isEmpty else { throw CocoaError(.fileReadCorruptFile) }
            if server == LANEndpoint.server {
                guard (1...65535).contains(config.lanPort) else { throw CocoaError(.fileReadCorruptFile) }
                return ["server": server, "token": token, "lanPort": config.lanPort,
                        "identity": saved.identity ?? NSNull(), "pairing": saved.pairing?.json ?? NSNull()]
            }
            guard let relay = config.relay(server),
                  saved.trust == nil || saved.trust == relay.verified,
                  saved.reclaim == nil || relay.verified != nil else { throw CocoaError(.fileReadCorruptFile) }
            return saved.json(relay, token: token)
        }
    }

    /// 全局媒体事件以外，必须同时命中当前广播、地址、该次注册的 token。控制码不参与查找。
    mutating func receive(_ e: JSON, broadcast: String) -> Bool {
        guard live.running, live.broadcast == broadcast else { return false }
        switch e.str("type") {
        case "video": live.watching = e.bool("active"); return true
        case "audio": live.audioActive = e.bool("active"); return true
        default: break
        }
        guard let server = e.str("server"), let token = e.str("token"), !token.isEmpty,
              var row = live.relays[server], row.token == token, app.sharedServers.contains(server) else { return false }
        let lan = server == LANEndpoint.server
        switch e.str("type") {
        case "lanAddresses":
            guard lan, let list = e["addresses"] as? [String] else { return false }
            var seen = Set<String>()
            row.addresses = list.filter { text in
                guard let endpoint = LANEndpoint(text), endpoint.address == text, endpoint.port == app.lanPort else { return false }
                return seen.insert(text).inserted
            }
        case "server":
            row.serverProblem = nil
            switch ServerState.parse(e.obj("state")) {
            case .connected: row.server = "connected"
            case .connecting: row.server = "connecting"
            case .disconnected(let p):
                row.server = "disconnected"
                row.serverProblem = Messages.problem(p)
                row.addresses = nil
            }
        case "registered":
            guard !lan, !row.resettingCode, let code = e.int("code"), (100000...999999).contains(code), let secret = e.str("secret"),
                  secret.count == 32, secret.allSatisfy({ $0.isASCII && $0.isHexDigit }),
                  let verified = app.relay(server)?.verified ?? profiles[server]?.trust else { return false }
            profiles[server, default: HostProfile()].trust = verified
            profiles[server, default: HostProfile()].reclaim = SavedHostCode(code: code, secret: secret)
            row.code = code
        case "released":
            guard !lan else { return false }
            profiles[server]?.reclaim = nil
            // Rust 先重置配对，再放弃旧控制码，最后才会有新的 registered。
            if row.resettingCode, let code = row.pairingCode {
                profiles[server, default: HostProfile()].pairing = PairingFile(code: code, locked: row.pairingLocked, paired: [])
            }
            row.resettingCode = false
            row.code = nil
        case "pairing":
            guard let state = e.obj("state"),
                  let pairing = try? JSONDecoder().decode(PairingFile.self, from: JSONSerialization.data(withJSONObject: state)),
                  !(row.forgettingPaired || row.resettingCode) || pairing.paired.isEmpty else { return false }
            if lan, let old = row.revokedPairingCode {
                let rotate = HostCommand(op: "newPairingCode", server: server, token: token)
                if pairing.code == old {
                    // 可能是队列中的旧事件，或核心随机得到了相同的码。绝不恢复已撤销的码。
                    if row.pairingCode == nil, !live.commands.contains(rotate) { live.commands.append(rotate) }
                    return false
                }
                live.commands.removeAll { $0 == rotate }
            }
            row.forgettingPaired = false
            if !row.resettingCode { profiles[server, default: HostProfile()].pairing = pairing }
            row.pairingCode = pairing.code
            row.pairingLocked = pairing.locked
            row.pairedCount = pairing.paired.count
        case "controllers":
            guard let list = e["list"] as? [JSON] else { return false }
            row.viewers = list.compactMap { viewer in
                guard let id = viewer.str("id"), !id.isEmpty else { return nil }
                return HostLive.Viewer(id: id, key: viewer.str("key") ?? "", name: viewer.str("name") ?? "",
                                       ip: viewer.str("ip") ?? "", safety: viewer.str("safety") ?? "",
                                       justPaired: viewer.bool("justPaired"))
            }
        case "identity":
            guard let key = e.str("key"), key.count == 64, key.allSatisfy({ $0.isASCII && $0.isHexDigit }),
                  profiles[server]?.identity == nil else { return false }
            profiles[server, default: HostProfile()].identity = key
        case "serverTrust":
            guard !lan else { return false }
            guard let fp = e.str("fp"), learnTrust(server, fp: fp) else {
                // 旧连接未使用现在的证书。撤销它，并立即用已确认的信任记录重连。
                live.relays[server] = nil
                return true
            }
        default:
            // iOS 永远只允许观看，不能写剪贴板、接收文件或注入输入。
            return false
        }
        live.relays[server] = row
        return true
    }
}
