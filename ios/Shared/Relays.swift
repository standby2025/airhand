import Darwin
import Foundation

/// 地址决定连接、证书和设备的归属，备注名只用于显示。
struct Relay: Codable, Equatable, Identifiable {
    var server: String
    var fingerprint = ""
    var name = ""
    var remembered: String?
    var share = false

    var id: String { server }
    var label: String { name.isEmpty ? server : name }
    var verified: String? { fingerprint.isEmpty ? remembered : fingerprint }
    var trustJson: Any {
        guard fingerprint.isEmpty, let remembered else { return NSNull() }
        return ["server": server, "fp": remembered]
    }

    /// 改备注或首次记住证书不需要重连。
    func needsRestart(_ next: Relay?) -> Bool {
        guard let next else { return true }
        return server != next.server || fingerprint != next.fingerprint || (remembered != nil && remembered != next.remembered)
    }

    static let maxRelays = 16
    static let maxName = 60

    /// 所有存储、选择和命令都用同一个地址。IPv6 交给系统解析，不能只比较拼写。
    static func canonicalAddress(_ value: String) -> String? {
        let s = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard s.utf8.count <= 512, let i = s.lastIndex(of: ":"), i != s.startIndex else { return nil }
        let host = s[..<i], port = s[s.index(after: i)...]
        guard port.allSatisfy({ $0.isASCII && $0.isNumber }), let n = UInt16(port), n > 0 else { return nil }
        if host.hasPrefix("["), host.hasSuffix("]") {
            let parts = host.dropFirst().dropLast().split(separator: "%", maxSplits: 1, omittingEmptySubsequences: false)
            guard let first = parts.first, !first.isEmpty else { return nil }
            let literal = String(first)
            var scope = ""
            if parts.count == 2 {
                guard parts[1].allSatisfy({ $0.isASCII && $0.isNumber }), let id = UInt32(parts[1]) else { return nil }
                if id != 0 { scope = "%\(id)" }
            }
            var ip = in6_addr()
            var buffer = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            guard !literal.utf8.contains(0), inet_pton(AF_INET6, literal, &ip) == 1,
                  inet_ntop(AF_INET6, &ip, &buffer, socklen_t(INET6_ADDRSTRLEN)) != nil else { return nil }
            return "[\(String(cString: buffer))\(scope)]:\(n)"
        }
        let domain = host.hasSuffix(".") ? host.dropLast() : host
        if domain.allSatisfy({ $0.isNumber || $0 == "." }) {
            let octets = host.split(separator: ".", omittingEmptySubsequences: false)
            guard octets.count == 4 else { return nil }
            for octet in octets {
                guard let n = UInt8(octet), String(n) == octet else { return nil }
            }
        } else {
            guard domain.utf8.count <= 253 else { return nil }
            for label in domain.split(separator: ".", omittingEmptySubsequences: false) {
                guard (1...63).contains(label.utf8.count), label.first != "-", label.last != "-",
                      label.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }) else { return nil }
            }
        }
        return "\(domain.lowercased()):\(n)"
    }

    static func normalizeFp(_ value: String) -> String? {
        let hex = value.filter { $0 != ":" && !$0.isWhitespace }
        guard value.allSatisfy(\.isWhitespace) || hex.count == 64 && hex.allSatisfy({ $0.isASCII && $0.isHexDigit }) else { return nil }
        return hex.lowercased()
    }

    static func validated(_ list: [Relay]) -> [Relay] {
        var seen = Set<String>()
        var result: [Relay] = []
        for var r in list {
            guard let address = canonicalAddress(r.server), let pin = normalizeFp(r.fingerprint) else { continue }
            r.server = address
            r.fingerprint = pin
            r.name = String(r.name.trimmingCharacters(in: .whitespacesAndNewlines).prefix(maxName))
            guard r.name.rangeOfCharacter(from: .controlCharacters) == nil else { continue }
            // 损坏的信任记录不能当成“尚未连接过”。
            if let fp = r.remembered {
                guard pin.isEmpty, let learned = normalizeFp(fp), !learned.isEmpty else { continue }
                r.remembered = learned
            }
            guard seen.insert(address).inserted else { continue }
            result.append(r)
            if result.count == maxRelays { break }
        }
        return result
    }
}

extension AppSettings {
    var selectedRelay: Relay { relay(selectedServer) ?? relays.first ?? Relay(server: "") }

    func relay(_ address: String) -> Relay? {
        guard let canonical = Relay.canonicalAddress(address) else { return nil }
        return relays.first { $0.server == canonical }
    }

    /// 换地址就是新建一个未开启共享的条目，不搬走原地址的信任或共享授权。
    mutating func setRelay(original: String?, address: String, fingerprint fp: String, name: String = "", forget: Bool = false) {
        let old = original.flatMap { relay($0) }
        guard original == nil || old != nil, let addr = Relay.canonicalAddress(address), let pin = Relay.normalizeFp(fp),
              !relays.contains(where: { $0.server != old?.server && $0.server == addr }) else { return }
        let label = String(name.trimmingCharacters(in: .whitespacesAndNewlines).prefix(Relay.maxName))
        guard label.rangeOfCharacter(from: .controlCharacters) == nil else { return }
        var entry = Relay(server: addr, fingerprint: pin, name: label)
        if let old, let i = relays.firstIndex(where: { $0.server == old.server }) {
            if old.server == addr {
                entry.share = old.share
                // 清空手填指纹不等于忘记已验证的证书。
                if pin.isEmpty && !forget { entry.remembered = old.verified }
            }
            relays[i] = entry
            if selectedServer == old.server { selectedServer = addr }
        } else if relays.count < Relay.maxRelays {
            relays.append(entry)
            selectedServer = addr
            useLAN = false
        }
    }

    mutating func removeRelay(_ address: String) {
        guard let server = relay(address)?.server else { return }
        relays.removeAll { $0.server == server }
        if selectedServer == server { selectedServer = relays.first?.server ?? "" }
    }

    mutating func setSharing(_ address: String, enabled: Bool) {
        guard let server = Relay.canonicalAddress(address), let i = relays.firstIndex(where: { $0.server == server }) else { return }
        relays[i].share = enabled
    }

    mutating func learnTrust(_ address: String, fp: String) {
        guard let old = relay(address), old.verified == nil, let i = relays.firstIndex(where: { $0.server == old.server }),
              let learned = Relay.normalizeFp(fp), !learned.isEmpty else { return }
        relays[i].remembered = learned
    }
}
