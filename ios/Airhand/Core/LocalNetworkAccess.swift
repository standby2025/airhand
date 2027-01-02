import Darwin
import Network
import Observation
import UIKit

/// iOS 没有单独申请本地网络权限的 API。广播扩展在后台无法弹窗，所以开启局域网共享时
/// 由前台 App 先建立一条 UDP 路径。不发数据、不监听、不做服务发现；实际连接仍由核心负责。
@Observable
final class LocalNetworkAccess {
    private(set) var denied = false
    @ObservationIgnored private var probe: NWConnection?

    func request(to endpoint: LANEndpoint? = nil) {
        guard UIApplication.shared.applicationState == .active,
              let literal = endpoint?.host ?? Self.localDestination() else { return }
        let host: NWEndpoint.Host
        if let ip = IPv4Address(literal) { host = .ipv4(ip) }
        else if let ip = IPv6Address(literal) { host = .ipv6(ip) }
        else { return }
        probe?.cancel()
        let path = NWConnection(host: host, port: 9, using: .udp)
        probe = path
        path.stateUpdateHandler = { [weak self, weak path] state in
            guard let self, let path, self.probe === path else { return }
            switch state {
            case .ready: self.denied = false
            case .waiting:
                // 首次权限弹窗也会暂时进入 waiting。保留路径，允许后可直接转为 ready。
                self.denied = path.currentPath?.unsatisfiedReason == .localNetworkDenied
                return
            case .failed:
                self.denied = path.currentPath?.unsatisfiedReason == .localNetworkDenied
            default: return
            }
            path.cancel()
            self.probe = nil
        }
        path.start(queue: .main)
        DispatchQueue.main.asyncAfter(deadline: .now() + 15) { [weak self, weak path] in
            guard let self, let path, self.probe === path else { return }
            path.cancel()
            self.probe = nil
        }
    }

    /// 选取 Wi-Fi / 有线接口同一子网内与本机不同的数字地址，避免 connect 到自身绕过权限检查。
    private static func localDestination() -> String? {
        var head: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&head) == 0, let first = head else { return nil }
        defer { freeifaddrs(first) }
        var cursor = head
        while let item = cursor?.pointee {
            cursor = item.ifa_next
            guard let address = item.ifa_addr, item.ifa_flags & UInt32(IFF_UP) != 0 else { continue }
            let name = String(cString: item.ifa_name)
            guard name.hasPrefix("en") || name.hasPrefix("bridge") else { continue }
            switch Int32(address.pointee.sa_family) {
            case AF_INET:
                guard let netmask = item.ifa_netmask else { continue }
                var ip = UnsafeRawPointer(address).load(as: sockaddr_in.self).sin_addr
                let mask = UnsafeRawPointer(netmask).load(as: sockaddr_in.self).sin_addr
                let network = ip.s_addr & mask.s_addr
                let firstHost = network | UInt32(1).bigEndian
                ip.s_addr = firstHost == ip.s_addr ? network | UInt32(2).bigEndian : firstHost
                let host = withUnsafeBytes(of: &ip) { $0.map { String($0) }.joined(separator: ".") }
                if LANEndpoint("\(host):9") != nil { return host }
            case AF_INET6:
                var ip = UnsafeRawPointer(address).load(as: sockaddr_in6.self).sin6_addr
                withUnsafeMutableBytes(of: &ip) { $0[15] ^= 2 }
                var buffer = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
                guard inet_ntop(AF_INET6, &ip, &buffer, socklen_t(INET6_ADDRSTRLEN)) != nil else { continue }
                let host = String(cString: buffer)
                if LANEndpoint("[\(host)]:9") != nil { return host }
            default: break
            }
        }
        return nil
    }
}
