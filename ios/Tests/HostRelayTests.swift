import Foundation
import XCTest
@testable import Airhand

final class HostRelayTests: XCTestCase {
    private let home = "home:4433"
    private let work = "work:4433"
    private let a = String(repeating: "ab", count: 32)
    private let b = String(repeating: "cd", count: 32)
    private let broadcast = "test-broadcast"

    private func running() -> HostState {
        var app = AppSettings(seed: home, fingerprint: "")
        app.setRelay(original: nil, address: work, fingerprint: "")
        app.setSharing(work, enabled: true)
        var state = HostState(app: app, live: HostLive(running: true, updated: Date().timeIntervalSince1970, broadcast: broadcast))
        state.reconcile()
        return state
    }

    private func edit(_ state: inout HostState, _ change: (inout AppSettings) -> Void) {
        let old = state.settings
        var next = old
        change(&next)
        state.apply(next, replacing: old)
    }

    private func register(_ state: inout HostState, server: String, key: String, locked: Bool) throws {
        let token = try XCTUnwrap(state.live.relays[server]?.token)
        let events: [JSON] = [
            ["type": "identity", "key": key],
            ["type": "serverTrust", "fp": key],
            ["type": "registered", "code": 123456, "secret": String(key.prefix(32))],
            ["type": "server", "state": ["state": "connected"]],
            ["type": "pairing", "state": ["code": "012345", "locked": locked, "paired": [["key": key, "name": "Mac", "since": 1]]]],
            ["type": "controllers", "list": [["id": token, "key": key, "name": server]]],
        ]
        for var event in events {
            event["server"] = server
            event["token"] = token
            XCTAssertTrue(state.receive(event, broadcast: broadcast))
        }
    }

    func testSameCodesDoNotShareIdentityReclaimTrustPairingsOrViewers() throws {
        var state = running()
        let fresh = try state.registrations()
        XCTAssertEqual(fresh.count, 2)
        XCTAssertTrue(fresh.allSatisfy { $0["identity"] is NSNull && $0["reclaim"] is NSNull && $0["pairing"] is NSNull })
        try register(&state, server: home, key: a, locked: true)
        try register(&state, server: work, key: b, locked: false)
        let tokens = state.live.tokens
        XCTAssertNotEqual(tokens[home], tokens[work])
        XCTAssertEqual(state.live.relays[home]?.code, state.live.relays[work]?.code)
        XCTAssertEqual(state.live.relays[home]?.pairingLocked, true)
        XCTAssertEqual(state.live.relays[work]?.pairingLocked, false)
        XCTAssertEqual(state.live.relays[home]?.pairedCount, 1)
        XCTAssertEqual(state.live.viewers.map(\.name), [home, work])
        for row in try state.registrations() {
            let address = try XCTUnwrap(row.str("server"))
            let key = address == home ? a : b
            XCTAssertEqual(row.str("token"), tokens[address])
            XCTAssertEqual(row.str("identity"), key)
            XCTAssertEqual(row.obj("reclaim")?.str("secret"), String(key.prefix(32)))
            XCTAssertEqual(row.obj("trust")?.str("server"), address)
            XCTAssertEqual(row.obj("trust")?.str("fp"), key)
            XCTAssertEqual(row.obj("pairing")?.str("code"), "012345")
            let known = try XCTUnwrap(row.obj("pairing")?["paired"] as? [JSON])
            XCTAssertEqual(known.first?.str("key"), key)
        }
        let unchanged = state.profiles[work]
        let token = try XCTUnwrap(tokens[home])
        XCTAssertTrue(state.receive(["type": "released", "server": home, "token": token], broadcast: broadcast))
        XCTAssertNil(state.profiles[home]?.reclaim)
        XCTAssertNil(state.live.relays[home]?.code)
        XCTAssertTrue(state.receive(["type": "controllers", "server": home, "token": token, "list": [JSON]()], broadcast: broadcast))
        XCTAssertEqual(state.live.viewers.map(\.name), [work])
        XCTAssertEqual(state.profiles[work], unchanged)
        XCTAssertTrue(state.receive(["type": "video", "active": true], broadcast: broadcast))
        XCTAssertTrue(state.live.watching)
        XCTAssertFalse(state.receive(["type": "clipboard", "server": home, "token": token, "text": "ignored"], broadcast: broadcast))
    }

    func testRapidPauseResumeInvalidatesQueuedCommandsAndEventsWithoutRestartingPeers() throws {
        var state = running()
        try register(&state, server: home, key: a, locked: true)
        try register(&state, server: work, key: b, locked: false)
        let first = try XCTUnwrap(state.live.relays[home])
        let peer = try XCTUnwrap(state.live.relays[work])
        let previous = state.profiles
        XCTAssertTrue(state.enqueue("kickAll", server: home))
        XCTAssertTrue(state.enqueue("newPairingCode", server: work))
        XCTAssertTrue(state.enqueue("kickAll", server: work))
        XCTAssertTrue(state.enqueue("kickAll", server: nil))
        XCTAssertFalse(state.enqueue("newCode", server: nil))
        XCTAssertFalse(state.enqueue("stop", server: home))
        XCTAssertFalse(state.enqueue("kickAll", server: "missing:1"))
        edit(&state) { $0.setSharing(home, enabled: false) }
        XCTAssertNil(state.live.relays[home])
        edit(&state) { $0.setSharing(home, enabled: true) }
        // Two edits before a single notification/heartbeat.
        state.reconcile()
        XCTAssertNotEqual(state.live.relays[home]?.token, first.token)
        XCTAssertEqual(state.live.relays[home]?.code, 123456)
        XCTAssertEqual(state.live.relays[home]?.pairingLocked, true)
        XCTAssertEqual(state.live.relays[work], peer)
        let stale = HostCommand(op: "newCode", server: home, token: first.token)
        XCTAssertFalse(state.enqueue(stale, broadcast: broadcast))
        XCTAssertFalse(state.enqueue(HostCommand(op: "stop"), broadcast: "old"))
        XCTAssertEqual(state.profiles, previous)
        let commands = state.takeCommands()
        XCTAssertTrue(state.takeCommands().isEmpty)
        XCTAssertEqual(commands.map(\.op), ["newPairingCode", "kickAll", "kickAll"])
        XCTAssertEqual(commands[0].token, peer.token)
        XCTAssertEqual(commands[1].server, work)
        XCTAssertEqual(Json.parse(Json.encode(commands[2]))?.count, 1)
        for op in ["identity", "registered", "released", "controllers", "pairing", "serverTrust", "server"] {
            let old: JSON = ["type": op, "server": home, "token": first.token, "fp": b, "key": b, "list": [JSON]()]
            XCTAssertFalse(state.receive(old, broadcast: broadcast))
        }
        XCTAssertFalse(state.receive(["type": "released", "server": home, "token": peer.token], broadcast: broadcast))
        XCTAssertFalse(state.receive(["type": "released", "server": work, "token": peer.token], broadcast: "other-broadcast"))
        XCTAssertFalse(state.receive(["type": "released", "server": work], broadcast: broadcast))
        XCTAssertEqual(state.profiles, previous)
        XCTAssertEqual(state.live.relays[work], peer)
    }

    func testSharingConfirmationIsBoundToTheBroadcastAndRegistration() throws {
        var state = running()
        let token = try XCTUnwrap(state.live.tokens[home])
        XCTAssertTrue(state.setSharing(home, enabled: false, broadcast: broadcast, token: token))
        XCTAssertFalse(state.setSharing(home, enabled: true, broadcast: nil, token: nil))
        XCTAssertTrue(state.setSharing(home, enabled: true, broadcast: broadcast, token: nil))
        state.reconcile()
        XCTAssertNotEqual(state.live.tokens[home], token)
        XCTAssertFalse(state.setSharing(home, enabled: false, broadcast: broadcast, token: token))
        XCTAssertEqual(state.settings.relay(home)?.share, true)
    }

    func testRevocationSurvivesOldEventsAndStoppingBeforeRustReplies() throws {
        var state = running()
        try register(&state, server: home, key: a, locked: true)
        try register(&state, server: work, key: b, locked: false)
        let token = try XCTUnwrap(state.live.tokens[home])
        let other = state.profiles[work]
        let old: JSON = ["type": "pairing", "server": home, "token": token,
                         "state": ["code": "012345", "locked": true, "paired": [["key": a, "name": "Mac", "since": 1]]]]
        XCTAssertFalse(state.changeCodeOrPairing("forgetPaired", server: home))
        XCTAssertEqual(state.profiles[home]?.pairing?.paired, [])
        XCTAssertFalse(state.receive(old, broadcast: broadcast))
        XCTAssertFalse(state.changeCodeOrPairing("newCode", server: home))
        XCTAssertFalse(state.receive(old, broadcast: broadcast))
        XCTAssertFalse(state.receive(["type": "registered", "server": home, "token": token, "code": 123456,
                                      "secret": String(a.prefix(32))], broadcast: broadcast))
        XCTAssertNil(state.live.relays[home]?.code)
        XCTAssertNil(state.profiles[home]?.reclaim)
        XCTAssertNil(state.profiles[home]?.pairing)
        XCTAssertTrue(state.receive(["type": "pairing", "server": home, "token": token,
                                     "state": ["code": "234567", "locked": false, "paired": [JSON]()]], broadcast: broadcast))
        XCTAssertTrue(state.receive(["type": "released", "server": home, "token": token], broadcast: broadcast))
        XCTAssertEqual(state.profiles[home]?.pairing?.code, "234567")
        XCTAssertTrue(state.receive(["type": "registered", "server": home, "token": token, "code": 234567,
                                     "secret": String(a.prefix(32))], broadcast: broadcast))
        XCTAssertEqual(state.profiles[home]?.reclaim?.code, 234567)
        XCTAssertFalse(state.changeCodeOrPairing("newCode", server: home))
        state.live = HostLive()
        XCTAssertNil(state.profiles[home]?.reclaim)
        XCTAssertNil(state.profiles[home]?.pairing)
        XCTAssertEqual(state.profiles[home]?.identity, a)
        XCTAssertEqual(state.profiles[work], other)
    }

    func testPinAndTrustChangesRotateOnlyTheAffectedRegistration() throws {
        var state = running()
        try register(&state, server: home, key: a, locked: false)
        let original = state.live.tokens
        edit(&state) { $0.setRelay(original: home, address: home, fingerprint: "", name: "Office") }
        state.reconcile()
        XCTAssertEqual(state.live.tokens, original)
        edit(&state) { $0.setRelay(original: home, address: home, fingerprint: a) }
        state.reconcile()
        let pinned = state.live.tokens
        XCTAssertNotEqual(pinned[home], original[home])
        XCTAssertEqual(pinned[work], original[work])
        edit(&state) { $0.setRelay(original: home, address: home, fingerprint: "") }
        state.reconcile()
        XCTAssertNotEqual(state.live.tokens[home], pinned[home])
        XCTAssertEqual(state.settings.relay(home)?.remembered, a)
        XCTAssertEqual(state.profiles[home]?.identity, a)
        let previous = try XCTUnwrap(state.live.tokens[home])
        edit(&state) { $0.setRelay(original: home, address: home, fingerprint: "", forget: true) }
        state.reconcile()
        XCTAssertNil(state.profiles[home])
        XCTAssertNil(state.settings.relay(home)?.remembered)
        XCTAssertFalse(state.receive(["type": "serverTrust", "server": home, "token": previous, "fp": a], broadcast: broadcast))
        let fresh = try XCTUnwrap(try state.registrations().first { $0.str("server") == home })
        XCTAssertTrue(fresh["identity"] is NSNull && fresh["reclaim"] is NSNull && fresh["trust"] is NSNull)
        XCTAssertEqual(state.live.tokens[work], original[work])
    }

    func testExplicitCertificateRotationPreservesIdentityButForgettingItDoesNot() throws {
        var state = running()
        try register(&state, server: home, key: a, locked: false)
        let previous = try XCTUnwrap(state.profiles[home])
        edit(&state) { $0.setRelay(original: home, address: home, fingerprint: b) }
        state.reconcile()
        XCTAssertEqual(state.profiles[home]?.identity, previous.identity)
        XCTAssertEqual(state.profiles[home]?.reclaim, previous.reclaim)
        XCTAssertEqual(state.profiles[home]?.pairing, previous.pairing)
        XCTAssertEqual(state.settings.relay(home)?.verified, b)
        let row = try XCTUnwrap(try state.registrations().first { $0.str("server") == home })
        XCTAssertEqual(row.str("fingerprint"), b)
        XCTAssertTrue(row["trust"] is NSNull)
        edit(&state) { $0.setRelay(original: home, address: home, fingerprint: "", forget: true) }
        XCTAssertNil(state.profiles[home])
    }

    func testOfflineEditsMoveRemovalAndLastRelayStop() throws {
        var state = running()
        try register(&state, server: home, key: a, locked: true)
        try register(&state, server: work, key: b, locked: false)
        let unaffected = state.profiles[work]
        edit(&state) { $0.setSharing(home, enabled: false) }
        XCTAssertTrue(state.changeCodeOrPairing("forgetPaired", server: home))
        XCTAssertEqual(state.profiles[home]?.pairing?.paired.count, 0)
        XCTAssertEqual(state.profiles[home]?.pairing?.locked, true)
        XCTAssertTrue(state.changeCodeOrPairing("newCode", server: home))
        XCTAssertNil(state.profiles[home]?.reclaim)
        XCTAssertNil(state.profiles[home]?.pairing)
        XCTAssertEqual(state.profiles[home]?.identity, a)
        XCTAssertEqual(state.profiles[work], unaffected)
        edit(&state) { $0.setRelay(original: home, address: "moved:1", fingerprint: "") }
        XCTAssertNil(state.profiles[home])
        XCTAssertNil(state.profiles["moved:1"])
        XCTAssertEqual(state.settings.relay("moved:1")?.share, false)
        let token = try XCTUnwrap(state.live.tokens[work])
        edit(&state) { $0.removeRelay(work) }
        XCTAssertTrue(state.profiles.isEmpty)
        XCTAssertEqual(state.live.commands.map(\.op), ["stop"])
        edit(&state) { $0.setRelay(original: nil, address: work, fingerprint: "") }
        edit(&state) { $0.setSharing(work, enabled: true) }
        XCTAssertEqual(state.live.commands.map(\.op), ["stop"])
        XCTAssertFalse(state.receive(["type": "identity", "server": work, "token": token, "key": b], broadcast: broadcast))
        state.live = HostLive()
        edit(&state) { $0.setSharing("moved:1", enabled: true) }
        XCTAssertFalse(state.live.running)
        XCTAssertTrue(state.live.relays.isEmpty)
        XCTAssertFalse(state.enqueue("stop", server: nil))
    }

    func testAppAndExtensionShareTrustWithoutOverwritingTheProfileOrLosingCommands() throws {
        let store = HostStore(prefix: "test-\(UUID().uuidString)-")
        defer { [store.settingsFile, store.profilesFile, store.liveFile].forEach(SharedStore.remove) }
        let stale = running().app
        try SharedStore.put(store.settingsFile, stale)
        let before = try Data(contentsOf: SharedStore.url(store.settingsFile))
        let first = try store.transaction { state -> String in
            state.live = HostLive(running: true, updated: Date().timeIntervalSince1970, broadcast: broadcast)
            state.reconcile()
            XCTAssertTrue(state.learnTrust(home, fp: a))
            return try XCTUnwrap(state.live.tokens[home])
        }
        XCTAssertEqual(try Data(contentsOf: SharedStore.url(store.settingsFile)), before)
        try store.transaction { state in
            var edited = stale
            edited.deviceName = "Test phone"
            state.apply(edited, replacing: stale)
            XCTAssertEqual(state.settings.relay(home)?.remembered, a)
            XCTAssertTrue(state.receive(["type": "serverTrust", "server": home, "token": first, "fp": b], broadcast: broadcast))
            state.reconcile()
            XCTAssertNotEqual(state.live.tokens[home], first)
            XCTAssertEqual(state.settings.relay(home)?.remembered, a)
        }
        let addresses = [home, work]
        DispatchQueue.concurrentPerform(iterations: 8) { i in
            let queued = try? store.transaction { $0.enqueue("kickAll", server: addresses[i % 2]) }
            XCTAssertEqual(queued, true)
        }
        let saved = try store.transaction { $0 }
        XCTAssertEqual(saved.app.deviceName, "Test phone")
        XCTAssertNil(saved.app.relay(home)?.remembered)
        XCTAssertEqual(saved.settings.relay(home)?.remembered, a)
        XCTAssertEqual(saved.live.commands.count, 8)
        XCTAssertTrue(saved.live.commands.allSatisfy { $0.valid(for: saved.live) })
    }
}
