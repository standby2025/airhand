import XCTest
@testable import Airhand

final class SessionConnectionTests: XCTestCase {
    func testFailureAndCloseUseSuppliedDelaysAndCountsWithoutReplayingPairing() {
        let q = Quality(fps: 30, kbps: 4000, maxShort: 1080, adaptive: true, codec: .h264)
        var phases: [RemoteSession.Phase] = []
        var attempts: [JSON] = []
        var disconnected: [Int] = []
        var times: [UInt64] = []
        weak var target: SessionConnection?
        let connection = SessionConnection(code: "123456") { _, cmd in
            if cmd.str("cmd") == "disconnect" {
                disconnected.append(cmd.int("sid") ?? -1)
                return [:]
            }
            attempts.append(cmd)
            times.append(DispatchTime.now().uptimeNanoseconds)
            target?.hostOnline("123456") // must not release an "after" timer
            switch attempts.count {
            case 1: return ["err": ["kind": "serverLost", "recovery": ["action": "after", "delayMs": 25, "failures": 17]]]
            case 2: return ["ok": ["sid": 4]]
            default: return ["err": ["kind": "hostBusy", "recovery": ["action": "stop"]]]
            }
        }
        target = connection
        connection.relay(1, .connected)
        connection.run(pairing: "482913", phase: { phases.append($0) }, command: { pin, failures, automatic in
            Commands.connect(code: "123456", resume: nil, settings: q, mode: .terminal, hostKey: nil, pairing: pin,
                             audio: false, automatic: automatic, failures: failures)
        }) { _, _, _ in
            return .closed(["type": "closed", "reason": ["kind": "hostEnded"],
                            "recovery": ["action": "after", "delayMs": 35, "failures": 0]])
        }
        XCTAssertEqual(attempts.map { $0.int("failures") ?? 0 }, [0, 17, 0])
        XCTAssertEqual(disconnected, [4])
        XCTAssertEqual(attempts.map { $0.bool("automatic") }, [false, false, true])
        XCTAssertEqual(attempts.first?.str("pairing"), "482913")
        XCTAssertTrue(attempts.dropFirst().allSatisfy { $0["pairing"] is NSNull })
        XCTAssertEqual(phases, [.connecting, .reconnecting(Problem(kind: "hostEnded")), .ended(Problem(kind: "hostBusy"))])
        guard times.count == 3 else { return XCTFail("unexpected attempt count") }
        XCTAssertGreaterThanOrEqual(times[1] - times[0], 24_000_000)
        XCTAssertGreaterThanOrEqual(times[2] - times[1], 34_000_000)
    }

    private func startAttempts(_ connection: SessionConnection, transition: DispatchSemaphore) -> DispatchSemaphore {
        connection.relay(1, .connected)
        connection.hostOnline("123456") // stale notice before the first request
        let done = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            connection.run(pairing: nil, phase: { _ in transition.signal() },
                           command: { _, failures, _ in ["failures": failures] }) { _, _, _ in
                XCTFail("unexpected session")
                return nil
            }
            done.signal()
        }
        return done
    }

    func testOnlineCanBeatReplyButOnlyWakesItsOwnAttemptAndTarget() {
        let waiting = DispatchSemaphore(value: 0)
        weak var target: SessionConnection?
        var first = true
        let connection = SessionConnection(code: "123456") { h, _ in
            if first {
                first = false
                target?.hostOnline("123456")
            }
            if h == 1 { return ["err": ["kind": "hostOffline", "recovery": ["action": "whenOnline"]]] }
            XCTAssertEqual(h, 2)
            return ["err": ["kind": "hostBusy", "recovery": ["action": "stop"]]]
        }
        target = connection
        defer { connection.cancel() }
        let done = startAttempts(connection, transition: waiting)
        for _ in 0..<2 { XCTAssertEqual(waiting.wait(timeout: .now() + 2), .success) }
        connection.hostOnline("654321")
        XCTAssertEqual(waiting.wait(timeout: .now() + .milliseconds(50)), .timedOut)
        connection.relay(1, .disconnected(Problem(kind: "serverLost")))
        XCTAssertEqual(waiting.wait(timeout: .now() + .milliseconds(50)), .timedOut)
        connection.relay(2, .connected)
        XCTAssertEqual(done.wait(timeout: .now() + 2), .success)
    }

    func testRelayChangeDuringConnectReRegistersAndResetsTheFailureCount() {
        var handles: [Int64] = []
        var counts: [Int] = []
        weak var target: SessionConnection?
        let connection = SessionConnection(code: "123456") { h, cmd in
            handles.append(h)
            counts.append(cmd.int("failures") ?? -1)
            switch handles.count {
            case 1: return ["err": ["kind": "serverLost", "recovery": ["action": "after", "delayMs": 1, "failures": 8]]]
            case 2:
                target?.relay(1, .connecting)
                target?.relay(2, .connected)
                return ["err": ["kind": "hostOffline", "recovery": ["action": "whenOnline"]]]
            default: return ["err": ["kind": "hostBusy", "recovery": ["action": "stop"]]]
            }
        }
        target = connection
        defer { connection.cancel() }
        let done = startAttempts(connection, transition: DispatchSemaphore(value: 0))
        guard done.wait(timeout: .now() + 2) == .success else { return XCTFail("missed relay change") }
        XCTAssertEqual(handles, [1, 1, 2])
        XCTAssertEqual(counts, [0, 8, 0])
    }

    func testManualRetryAndCancellationReleaseQuietWait() {
        let waiting = DispatchSemaphore(value: 0)
        let connection = SessionConnection(code: "123456") { _, _ in
            ["err": ["kind": "hostOffline", "recovery": ["action": "whenOnline"]]]
        }
        let done = startAttempts(connection, transition: waiting)
        XCTAssertEqual(waiting.wait(timeout: .now() + 2), .success)
        XCTAssertEqual(waiting.wait(timeout: .now() + .milliseconds(50)), .timedOut)
        connection.retryNow()
        XCTAssertEqual(waiting.wait(timeout: .now() + 2), .success)
        connection.cancel()
        XCTAssertEqual(done.wait(timeout: .now() + 2), .success)
        XCTAssertEqual(waiting.wait(timeout: .now()), .timedOut)
    }

    func testCancellationInterruptsBackoff() {
        let transition = DispatchSemaphore(value: 0)
        let connection = SessionConnection(code: "123456") { _, _ in
            ["err": ["kind": "serverLost", "recovery": ["action": "after", "delayMs": 30000, "failures": 2]]]
        }
        let done = startAttempts(connection, transition: transition)
        XCTAssertEqual(transition.wait(timeout: .now() + 2), .success)
        connection.cancel()
        XCTAssertEqual(done.wait(timeout: .now() + 2), .success)
        XCTAssertEqual(transition.wait(timeout: .now()), .timedOut)
    }

    func testCloseDuringConnectDisconnectsLateGrant() {
        var sent: [String] = []
        weak var target: SessionConnection?
        let connection = SessionConnection(code: "123456") { _, cmd in
            sent.append(cmd.str("cmd") ?? "")
            target?.cancel()
            return ["ok": ["sid": 9]]
        }
        target = connection
        connection.relay(1, .connected)
        connection.run(pairing: nil, phase: { _ in XCTFail("unexpected phase") },
                       command: { _, _, _ in ["cmd": "connect"] }) { _, _, _ in
            XCTFail("cancelled grant")
            return nil
        }
        XCTAssertEqual(sent, ["connect", "disconnect"])
    }

    func testCancellationAndSessionExitReleaseTheSameGrantOnce() {
        let released = DispatchSemaphore(value: 0)
        let connection = SessionConnection(code: "123456") { _, cmd in
            if cmd.str("cmd") == "disconnect" {
                XCTAssertEqual(cmd.int("sid"), 7)
                released.signal()
            }
            return ["ok": ["sid": 7]]
        }
        connection.relay(1, .connected)
        connection.run(pairing: nil, phase: { _ in XCTFail("unexpected phase") },
                       command: { _, _, _ in [:] }) { _, _, _ in
            connection.cancel()
            XCTAssertEqual(released.wait(timeout: .now() + 2), .success)
            return .bridgeLost(Problem(kind: "sessionEnded"))
        }
        XCTAssertEqual(released.wait(timeout: .now()), .timedOut)
    }
}
