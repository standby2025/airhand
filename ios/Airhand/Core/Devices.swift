import Foundation
import Observation

/// 只在本机存储用。`lan/私网地址:端口` 与每台中转的 `服务器/六位码` 分开保存。
func deviceKey(_ server: String, _ code: String) -> String { "\(server.lowercased())/\(code)" }

/// “我的设备”里的一台设备：连接成功时自动保存，下次点一下就连
struct SavedDevice: Codable, Equatable, Identifiable {
    var code: String
    /// 对方报告的名称
    var name: String
    /// 用户起的名字（优先显示）
    var alias: String = ""
    var hostOs: String = ""
    var lastConnected: Double = 0
    /// 重连凭证（32 位十六进制）
    var resume: String = ""
    /// 对方的端到端加密公钥（64 位十六进制）：之后只认它
    var hostKey: String? = nil
    /// 只用于新建的远程桌面。
    var autoPrivacy = false
    var autoHostMute = false
    var server: String
    var id: String { deviceKey(server, code) }
    var title: String { !alias.isEmpty ? alias : (!name.isEmpty ? name : Code.format(code)) }
    var os: OsKind { OsKind.of(hostOs) }

    /// 损坏的局域网记录不能成为另一个目标，也不携带任何中转重连令牌。
    var validated: Self? {
        guard !server.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        guard server.lowercased() == LANEndpoint.server else { return self }
        guard server == LANEndpoint.server, LANEndpoint(code)?.address == code else { return nil }
        var saved = self
        saved.resume = ""
        return saved
    }
}

/// 每条控制端连接只订阅本服务器的设备。状态只在内存里，缺少记录表示未知。
struct DeviceWatch {
    private struct Target: Equatable {
        let id: String
        let code: Int
        let resume: [Int]
    }

    private let server: String
    private var targets: [Target] = []
    private var generation: UInt32 = 0
    private var connected = false
    private(set) var presence: [String: Bool] = [:]

    init(server: String) { self.server = server.lowercased() }

    mutating func replace(_ devices: [SavedDevice]) -> JSON? {
        guard server != LANEndpoint.server else { return nil }
        var next: [Target] = []
        var seen = Set<Int>()
        for d in devices {
            guard !server.isEmpty, d.server.lowercased() == server,
                  Code.parse(d.code) == d.code, let code = Int(d.code),
                  d.resume.allSatisfy({ $0.isASCII && $0.isHexDigit }),
                  let resume = Resume.toJson(d.resume) as? [Int],
                  seen.insert(code).inserted else { continue }
            next.append(Target(id: d.id, code: code, resume: resume))
            if next.count == 128 { break }
        }
        guard next != targets else { return nil }
        targets = next
        return connected ? command() : nil
    }

    mutating func setConnected(_ value: Bool) -> JSON? {
        guard connected != value else { return nil }
        connected = value
        // 断线时也清除 Rust 端的旧订阅，防止离线期间移除的设备被自动重新订阅。
        return targets.isEmpty ? nil : command()
    }

    private mutating func command() -> JSON {
        generation &+= 1
        presence = [:]
        let devices: [JSON] = connected ? targets.map { ["code": $0.code, "resume": $0.resume] } : []
        return ["cmd": "watchDevices", "generation": generation, "devices": devices]
    }

    mutating func apply(_ event: JSON) {
        guard connected, event.int("generation") == Int(generation),
              let online = event["online"] as? [Int], let offline = event["offline"] as? [Int] else { return }
        let up = Set(online), down = Set(offline)
        var snapshot: [String: Bool] = [:]
        for target in targets where up.contains(target.code) != down.contains(target.code) {
            snapshot[target.id] = up.contains(target.code)
        }
        presence = snapshot
    }
}

@Observable
final class DeviceStore {
    private(set) var list: [SavedDevice] = []
    private(set) var unsaved = false
    @ObservationIgnored var onChange: (([SavedDevice]) -> Void)?
    private let file: String

    /// 跳过损坏的记录，不影响同一文件中其他设备的凭证。
    private struct Entry: Decodable {
        let device: SavedDevice?
        init(from decoder: Decoder) { device = try? SavedDevice(from: decoder) }
    }

    init(file: String = "devices.json") {
        self.file = file
        list = (SharedStore.read(file, as: [Entry].self) ?? []).compactMap { $0.device?.validated }
        sort()
    }

    func get(_ id: String) -> SavedDevice? { list.first { $0.id == id } }
    func devices(on server: String) -> [SavedDevice] { list.filter { $0.server.lowercased() == server.lowercased() } }

    /// 开始会话时记下（名称、系统、凭证、对方公钥）
    func connected(server: String, code: String, name: String, os: String, resume: String, hostKey: String?) {
        var d = get(deviceKey(server, code)) ?? SavedDevice(code: code, name: name, server: server)
        if !name.isEmpty { d.name = name }
        if !os.isEmpty { d.hostOs = os }
        if !resume.isEmpty { d.resume = resume }
        if let hostKey, !hostKey.isEmpty { d.hostKey = hostKey }
        d.lastConnected = Date().timeIntervalSince1970
        put(d)
    }

    func rename(_ id: String, to alias: String) {
        guard let i = list.firstIndex(where: { $0.id == id }) else { return }
        list[i].alias = alias.trimmingCharacters(in: .whitespacesAndNewlines)
        save()
    }

    func setAutoPrivacy(_ id: String, on: Bool) {
        guard let i = list.firstIndex(where: { $0.id == id }) else { return }
        list[i].autoPrivacy = on
        save()
    }

    func setAutoHostMute(_ id: String, on: Bool) {
        guard let i = list.firstIndex(where: { $0.id == id }) else { return }
        list[i].autoHostMute = on
        save()
    }

    func remove(_ id: String) {
        list.removeAll { $0.id == id }
        save()
    }

    func restore(_ d: SavedDevice) {
        guard get(d.id) == nil else { return }
        put(d)
    }

    private func put(_ d: SavedDevice) {
        guard let d = d.validated else { return }
        list.removeAll { $0.id == d.id }
        list.append(d)
        save()
    }

    func clear() {
        list = []
        save()
    }

    private func sort() { list.sort { $0.lastConnected > $1.lastConnected } }

    private func save() {
        sort()
        persist()
        onChange?(list)
    }

    func retrySave() {
        if unsaved { persist() }
    }

    private func persist() {
        do {
            try SharedStore.put(file, list)
            unsaved = false
        } catch {
            unsaved = true
        }
    }
}
