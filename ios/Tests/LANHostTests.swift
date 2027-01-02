import Foundation
import XCTest
@testable import Airhand

final class LANHostTests: XCTestCase {
    private let broadcast = "test-broadcast"
    private let lan = LANEndpoint.server
    private let relay = "home:4433"
    private let a = String(repeating: "ab", count: 32)
    private let b = String(repeating: "cd", count: 32)

    private var live: HostLive {
        HostLive(running: true, updated: Date().timeIntervalSince1970, broadcast: broadcast)
    }

    func testHostIsDisabledByDefaultAndInvalidPortsFailClosed() throws {
        for data in ["{}", #"{"lanEnabled":true}"#, #"{"lanEnabled":true,"lanPort":0}"#,
                     #"{"lanEnabled":true,"lanPort":65536}"#, #"{"lanEnabled":"yes","lanPort":4434}"#] {
            let app = try JSONDecoder().decode(AppSettings.self, from: Data(data.utf8))
            XCTAssertFalse(app.lanEnabled)
            XCTAssertEqual(app.lanPort, 4434)
            XCTAssertTrue(app.sharedServers.isEmpty)
        }
        var state = HostState(app: AppSettings(seed: ""))
        XCTAssertFalse(state.setSharing(lan, enabled: true, broadcast: nil, token: nil, lanPort: 0))
        XCTAssertFalse(state.setSharing(lan, enabled: true, broadcast: nil, token: nil, lanPort: 65536))
        XCTAssertTrue(state.setSharing(lan, enabled: true, broadcast: nil, token: nil, lanPort: 54321))
        state.reconcile()
        XCTAssertFalse(state.live.running)
        XCTAssertTrue(state.live.relays.isEmpty)
        XCTAssertEqual(state.settings.sharedServers, [lan])
        XCTAssertEqual(state.settings.lanPort, 54321)
        XCTAssertTrue(state.settings.relays.isEmpty)
        let saved = try JSONDecoder().decode(AppSettings.self, from: JSONEncoder().encode(state.settings))
        XCTAssertEqual(saved, state.settings)
    }

    func testAddressEventsOnlyApplyToTheActiveListenerAndPort() throws {
        var app = AppSettings(seed: relay, fingerprint: "")
        app.lanEnabled = true
        var state = HostState(app: app, live: live)
        state.reconcile()
        let token = try XCTUnwrap(state.live.tokens[lan])
        let other = try XCTUnwrap(state.live.tokens[relay])
        let addresses = ["192.168.1.2:4434", "[fd00::1]:4434"]
        let bad = ["192.168.1.2:1", "[fc::1]:4434", "8.8.8.8:4434", "host.local:4434", "10.0.1.1:4434?key=secret"]
        func event(_ list: [String], server: String, token: String) -> JSON {
            ["type": "lanAddresses", "server": server, "token": token, "addresses": list]
        }
        XCTAssertFalse(state.receive(event(addresses, server: relay, token: other), broadcast: broadcast))
        XCTAssertFalse(state.receive(event(addresses, server: lan, token: other), broadcast: broadcast))
        let current = event(addresses + bad + addresses, server: lan, token: token)
        XCTAssertFalse(state.receive(current, broadcast: "stale"))
        XCTAssertTrue(state.receive(current, broadcast: broadcast))
        XCTAssertEqual(state.live.relays[lan]?.addresses, addresses)
        XCTAssertNil(state.live.relays[relay]?.addresses)
        let snapshot = try JSONDecoder().decode(HostLive.self, from: JSONEncoder().encode(state.live))
        XCTAssertEqual(snapshot.relays[lan]?.addresses, addresses)
        XCTAssertTrue(state.receive(event([], server: lan, token: token), broadcast: broadcast))
        XCTAssertEqual(state.live.relays[lan]?.addresses, [])
        XCTAssertTrue(state.receive(current, broadcast: broadcast))
        XCTAssertTrue(state.receive(["type": "server", "server": lan, "token": token, "state": ["state": "disconnected"]],
                                    broadcast: broadcast))
        XCTAssertNil(state.live.relays[lan]?.addresses)
        XCTAssertFalse(state.setSharing(lan, enabled: true, broadcast: broadcast, token: other, lanPort: 1234))
        XCTAssertTrue(state.enqueue("kickAll", server: lan))
        XCTAssertTrue(state.enqueue("kickAll", server: relay))
        XCTAssertTrue(state.setSharing(lan, enabled: true, broadcast: broadcast, token: token, lanPort: 1234))
        XCTAssertNil(state.live.tokens[lan])
        state.reconcile()
        XCTAssertNotEqual(state.live.tokens[lan], token)
        XCTAssertEqual(state.live.tokens[relay], other)
        XCTAssertFalse(state.receive(current, broadcast: broadcast))
        XCTAssertFalse(state.setSharing(lan, enabled: false, broadcast: broadcast, token: token))
        XCTAssertEqual(state.takeCommands(), [HostCommand(op: "kickAll", server: relay, token: other)])
        XCTAssertTrue(state.setSharing(relay, enabled: false, broadcast: broadcast, token: other))
        XCTAssertTrue(state.live.commands.isEmpty)
        XCTAssertTrue(state.setSharing(lan, enabled: false, broadcast: broadcast, token: state.live.tokens[lan]))
        XCTAssertEqual(state.live.commands, [HostCommand(op: "stop")])
    }

    func testLANProfilePersistsSeparatelyWithoutTrustReclaimOrControlCode() throws {
        let store = HostStore(prefix: "lan-test-\(UUID().uuidString)-")
        defer { [store.settingsFile, store.profilesFile, store.liveFile].forEach(SharedStore.remove) }
        var app = AppSettings(seed: relay, fingerprint: a)
        app.lanEnabled = true
        try SharedStore.put(store.settingsFile, app)
        let pairing: JSON = ["code": "012345", "locked": true, "paired": [["key": a, "name": "Mac", "since": 1] as JSON]]
        try store.transaction { state in
            state.live = live
            state.reconcile()
            let initial = try state.registrations()
            XCTAssertEqual(initial.count, 2)
            let local = try XCTUnwrap(initial.first { $0.str("server") == lan })
            XCTAssertEqual(Set(local.keys), Set(["server", "token", "lanPort", "identity", "pairing"]))
            XCTAssertEqual(local.int("lanPort"), 4434)
            XCTAssertTrue(local["identity"] is NSNull)
            XCTAssertTrue(local["pairing"] is NSNull)
            let token = try XCTUnwrap(local.str("token"))
            let other = try XCTUnwrap(state.live.tokens[relay])
            XCTAssertTrue(state.receive(["type": "identity", "server": relay, "token": other, "key": a], broadcast: broadcast))
            XCTAssertTrue(state.receive(["type": "identity", "server": lan, "token": token, "key": b], broadcast: broadcast))
            XCTAssertTrue(state.receive(["type": "pairing", "server": lan, "token": token, "state": pairing], broadcast: broadcast))
            XCTAssertFalse(state.receive(["type": "serverTrust", "server": lan, "token": token, "fp": a], broadcast: broadcast))
            XCTAssertFalse(state.receive(["type": "registered", "server": lan, "token": token, "code": 123456,
                                          "secret": String(a.prefix(32))], broadcast: broadcast))
            XCTAssertFalse(state.receive(["type": "released", "server": lan, "token": token], broadcast: broadcast))
            XCTAssertFalse(state.enqueue("newCode", server: lan))
            XCTAssertFalse(state.changeCodeOrPairing("newCode", server: lan))
            XCTAssertEqual(state.live.tokens[lan], token)
            XCTAssertNil(state.live.relays[lan]?.code)
            XCTAssertTrue(state.setSharing(lan, enabled: false, broadcast: broadcast, token: token))
            XCTAssertEqual(state.live.tokens[relay], other)
            XCTAssertEqual(try state.registrations().count, 1)
            state.live = HostLive()
        }
        try store.transaction { state in
            XCTAssertEqual(state.profiles[lan]?.identity, b)
            XCTAssertNil(state.profiles[lan]?.trust)
            XCTAssertNil(state.profiles[lan]?.reclaim)
            XCTAssertEqual(state.profiles[relay]?.identity, a)
            XCTAssertNil(state.profiles[relay]?.pairing)
            XCTAssertTrue(state.setSharing(lan, enabled: true, broadcast: nil, token: nil, lanPort: 5555))
            state.live = live
            state.reconcile()
            let registration = try XCTUnwrap(state.live.relays[lan])
            XCTAssertTrue(registration.pairingLocked)
            XCTAssertEqual(registration.pairedCount, 1)
            XCTAssertNil(registration.addresses)
            let wire = try XCTUnwrap(try state.registrations().first { $0.str("server") == lan })
            XCTAssertEqual(wire.int("lanPort"), 5555)
            XCTAssertEqual(wire.str("identity"), b)
            XCTAssertEqual(wire.obj("pairing")?.str("code"), "012345")
            XCTAssertTrue(state.enqueue("forgetPaired", server: lan))
            XCTAssertFalse(state.receive(["type": "pairing", "server": lan, "token": registration.token, "state": pairing],
                                         broadcast: broadcast))
            state.live = HostLive()
        }
        let saved = try store.transaction { $0 }
        XCTAssertEqual(saved.profiles[lan]?.pairing?.paired, [])
        XCTAssertEqual(saved.profiles[lan]?.pairing?.locked, true)
        XCTAssertEqual(saved.profiles[lan]?.identity, b)
    }

    func testLANDoesNotConsumeARelaySlot() throws {
        var app = AppSettings(seed: "")
        for n in 1...Relay.maxRelays {
            let address = "example.com:\(n)"
            app.setRelay(original: nil, address: address, fingerprint: "")
            app.setSharing(address, enabled: true)
        }
        app.lanEnabled = true
        var state = HostState(app: app, live: live)
        state.reconcile()
        XCTAssertEqual(state.live.relays.count, Relay.maxRelays + 1)
        XCTAssertEqual(try state.registrations().filter { $0.str("server") == lan }.count, 1)
    }

    func testOfflineConsentRetiresSuspendedBroadcastBeforeItCanEnableLAN() throws {
        var state = HostState(app: AppSettings(seed: relay, fingerprint: ""), live: live)
        state.reconcile()
        let token = try XCTUnwrap(state.live.tokens[relay])
        XCTAssertTrue(state.enqueue("kickAll", server: relay))
        state.live.updated -= 10
        XCTAssertFalse(state.live.isLive)
        XCTAssertFalse(state.setSharing(lan, enabled: true, broadcast: broadcast, token: nil))
        XCTAssertTrue(state.setSharing(lan, enabled: true, broadcast: nil, token: nil))
        XCTAssertTrue(state.app.lanEnabled)
        XCTAssertEqual(state.live, HostLive())
        state.reconcile()
        XCTAssertTrue(state.live.tokens.isEmpty)
        XCTAssertFalse(state.receive(["type": "identity", "server": relay, "token": token, "key": a], broadcast: broadcast))
        XCTAssertFalse(state.receive(["type": "video", "active": true], broadcast: broadcast))
        state.live = HostLive(running: true, updated: Date().timeIntervalSince1970, broadcast: "next")
        state.reconcile()
        XCTAssertNotNil(state.live.tokens[lan])
        XCTAssertNotEqual(state.live.tokens[relay], token)
    }

    func testPendingRotationSurvivesPortSwitchAndBroadcastStopWithoutForgettingKeys() throws {
        let original = PairingFile(code: "012345", locked: true, paired: [.init(key: a, name: "Desk", since: 1)])
        var app = AppSettings(seed: "")
        app.lanEnabled = true
        var state = HostState(app: app, profiles: [lan: HostProfile(identity: b, pairing: original)], live: live)
        state.reconcile()
        let token = try XCTUnwrap(state.live.tokens[lan])
        XCTAssertTrue(state.enqueue("newPairingCode", server: lan))
        XCTAssertFalse(state.enqueue("newPairingCode", server: lan))
        XCTAssertNil(state.live.relays[lan]?.pairingCode)
        let stale: JSON = ["type": "pairing", "server": lan, "token": token, "state": original.json]
        XCTAssertFalse(state.receive(stale, broadcast: broadcast))
        XCTAssertTrue(state.setSharing(lan, enabled: true, broadcast: broadcast, token: token, lanPort: 5222))
        state.reconcile()
        XCTAssertFalse(state.receive(stale, broadcast: broadcast))
        XCTAssertTrue(state.live.commands.isEmpty)
        let replacement = try XCTUnwrap(state.profiles[lan]?.pairing)
        XCTAssertNotEqual(replacement.code, original.code)
        XCTAssertEqual(replacement.code.count, 6)
        XCTAssertFalse(replacement.locked)
        XCTAssertEqual(replacement.paired, original.paired)
        XCTAssertEqual(try state.registrations().first?.obj("pairing")?.str("code"), replacement.code)
        XCTAssertTrue(state.enqueue("newPairingCode", server: lan))
        XCTAssertEqual(state.takeCommands().map(\.op), ["newPairingCode"])
        // 命令已由扩展取走，但回报事件到达前直播被系统结束。
        let saved = try JSONDecoder().decode([String: HostProfile].self, from: JSONEncoder().encode(state.profiles))
        var restarted = HostState(app: state.settings, profiles: saved, live: live)
        restarted.reconcile()
        let restored = try XCTUnwrap(restarted.live.relays[lan])
        XCTAssertNotEqual(restored.pairingCode, replacement.code)
        XCTAssertEqual(restored.pairedCount, 1)
        XCTAssertEqual(restarted.profiles[lan]?.identity, b)
        XCTAssertEqual(restarted.profiles[lan]?.pairing?.paired, original.paired)
    }

    func testRotationAcknowledgementRejectsDelayedOldPINEvents() throws {
        let original = PairingFile(code: "123456", locked: false, paired: [])
        var app = AppSettings(seed: "")
        app.lanEnabled = true
        var state = HostState(app: app, profiles: [lan: HostProfile(identity: b, pairing: original)], live: live)
        state.reconcile()
        let token = try XCTUnwrap(state.live.tokens[lan])
        XCTAssertTrue(state.enqueue("newPairingCode", server: lan))
        XCTAssertEqual(state.takeCommands().count, 1)
        let stale: JSON = ["type": "pairing", "server": lan, "token": token, "state": original.json]
        XCTAssertFalse(state.receive(stale, broadcast: broadcast))
        let fresh = PairingFile(code: "654321", locked: false, paired: [])
        XCTAssertTrue(state.receive(["type": "pairing", "server": lan, "token": token, "state": fresh.json], broadcast: broadcast))
        XCTAssertTrue(state.takeCommands().isEmpty)
        XCTAssertFalse(state.receive(stale, broadcast: broadcast))
        XCTAssertEqual(state.profiles[lan]?.pairing, fresh)
        XCTAssertEqual(state.live.relays[lan]?.pairingCode, fresh.code)
    }

    /// 只检查本机桥和授权，不要求模拟器有可绑定的私网接口。
    func testLANOnlyBroadcastBridgeAndHotPortChange() throws {
        var app = AppSettings(seed: "")
        app.lanEnabled = true
        app.lanPort = Int.random(in: 49152...65534)
        var state = HostState(app: app, live: live)
        state.reconcile()
        let token = try XCTUnwrap(state.live.tokens[lan])
        let config: JSON = [
            "version": "test", "platform": "ios", "input": false, "viewOnly": true,
            "codecs": ["h264"], "displays": [JSON](), "relays": try state.registrations(),
        ]
        let handle = try Native.hostStart(Json.string(config))
        defer { Native.hostStop(handle) }
        for _ in 0..<30 {
            guard let text = Native.hostPollEvent(handle, 100), let event = Json.parse(text) else { continue }
            XCTAssertNotEqual(event.str("type"), "registered")
            _ = state.receive(event, broadcast: broadcast)
            if state.profiles[lan]?.pairing != nil, state.live.relays[lan]?.addresses != nil { break }
        }
        XCTAssertNotNil(state.profiles[lan]?.identity)
        XCTAssertNotNil(state.profiles[lan]?.pairing)
        XCTAssertNotNil(state.live.relays[lan]?.addresses)
        XCTAssertNil(state.live.relays[lan]?.code)
        XCTAssertTrue(state.setSharing(lan, enabled: true, broadcast: broadcast, token: token, lanPort: app.lanPort + 1))
        state.reconcile()
        let update: JSON = ["op": "setRelays", "relays": try state.registrations()]
        XCTAssertNil(Native.hostCall(handle, Json.string(update)))
        let stale = HostCommand(op: "newPairingCode", server: lan, token: token)
        let current = HostCommand(op: "newPairingCode", server: lan, token: try XCTUnwrap(state.live.tokens[lan]))
        XCTAssertNotNil(Native.hostCall(handle, Json.encode(stale)))
        XCTAssertNil(Native.hostCall(handle, Json.encode(current)))
    }
}
