import Foundation
import XCTest
@testable import Airhand

/// Run the real Swift → Rust bridge without ReplayKit or a reachable relay.
final class HostBridgeTests: XCTestCase {
    func testTwoRegistrationsOnOneBroadcastHandle() throws {
        let home = "127.0.0.1:1", work = "127.0.0.1:2"
        var app = AppSettings(seed: home, fingerprint: "")
        app.setRelay(original: nil, address: work, fingerprint: "")
        app.setSharing(work, enabled: true)
        let broadcast = UUID().uuidString
        var state = HostState(app: app, live: HostLive(running: true, updated: Date().timeIntervalSince1970, broadcast: broadcast))
        state.reconcile()
        let cfg: JSON = [
            "version": "test", "platform": "ios", "input": false, "viewOnly": true,
            "codecs": ["h264"], "displays": [JSON](), "relays": try state.registrations(),
        ]
        let h = try Native.hostStart(Json.string(cfg))
        defer { Native.hostStop(h) }
        for _ in 0..<24 {
            if state.profiles.values.filter({ $0.identity != nil && $0.pairing != nil }).count == 2 { break }
            guard let text = Native.hostPollEvent(h, 100), let event = Json.parse(text) else { continue }
            _ = state.receive(event, broadcast: broadcast)
        }
        let identities = state.profiles.values.compactMap(\.identity)
        XCTAssertEqual(Set(identities).count, 2)
        XCTAssertNotNil(state.profiles[home]?.pairing)
        XCTAssertNotNil(state.profiles[work]?.pairing)
        let removed = HostCommand(op: "kickAll", server: home, token: try XCTUnwrap(state.live.tokens[home]))
        let retained = HostCommand(op: "newPairingCode", server: work, token: try XCTUnwrap(state.live.tokens[work]))
        var edited = app
        edited.setSharing(home, enabled: false)
        state.apply(edited, replacing: app)
        state.reconcile()
        let update: JSON = ["op": "setRelays", "relays": try state.registrations()]
        XCTAssertNil(Native.hostCall(h, Json.string(update)))
        XCTAssertNotNil(Native.hostCall(h, Json.encode(removed)))
        XCTAssertNil(Native.hostCall(h, Json.encode(retained)))
    }
}
