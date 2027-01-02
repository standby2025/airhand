import Foundation
import XCTest
@testable import Airhand

final class RelayTests: XCTestCase {
    private let home = "home:4433"
    private let work = "work:4433"
    private let a = String(repeating: "ab", count: 32)
    private let b = String(repeating: "12", count: 32)

    func testDeviceWatchFiltersCredentialsAndKeepsMostRecent128() throws {
        let token = String(repeating: "ab", count: 16)
        var watch = DeviceWatch(server: home)
        var list = [
            SavedDevice(code: "500000", name: "Other", resume: String(repeating: "cd", count: 16), server: work),
            SavedDevice(code: "123456", name: "Invalid server", resume: token, server: ""),
            SavedDevice(code: "012345", name: "Invalid", resume: token, server: home),
            SavedDevice(code: "234567", name: "Short", resume: "ab", server: home),
            SavedDevice(code: "345678", name: "Signed", resume: String(repeating: "-1", count: 16), server: home),
        ]
        for i in 0..<130 {
            list.append(SavedDevice(code: String(500000 + i), name: "Desk", resume: token, server: home))
        }
        XCTAssertNil(watch.replace(list))
        let command = try XCTUnwrap(watch.setConnected(true))
        let wire = try XCTUnwrap(Json.parse(Json.string(command)))
        XCTAssertEqual(wire.str("cmd"), "watchDevices")
        let targets = try XCTUnwrap(wire["devices"] as? [JSON])
        XCTAssertEqual(targets.compactMap { $0.int("code") }, Array(500000...500127))
        XCTAssertEqual(targets.first?["resume"] as? [Int], Array(repeating: 0xab, count: 16))
        list[5].alias = "Renamed"
        XCTAssertNil(watch.replace(list))
    }

    func testDevicePresenceReplacementAndDisconnect() throws {
        let token = String(repeating: "ab", count: 16)
        var first = SavedDevice(code: "123456", name: "First", resume: token, server: home)
        let second = SavedDevice(code: "234567", name: "Second", resume: token, server: home)
        var watch = DeviceWatch(server: home)
        XCTAssertNil(watch.setConnected(true))
        let initial = try XCTUnwrap(watch.replace([first, second])?.int("generation"))
        let event: JSON = ["generation": initial, "online": [123456, 999999], "offline": [234567]]
        watch.apply(event)
        XCTAssertEqual(watch.presence, [first.id: true, second.id: false])
        watch.apply(["generation": initial, "online": [234567], "offline": [Int]()])
        XCTAssertEqual(watch.presence, [second.id: true])
        first.resume = String(repeating: "cd", count: 16)
        let renewed = try XCTUnwrap(watch.replace([first, second])?.int("generation"))
        watch.apply(event)
        XCTAssertTrue(watch.presence.isEmpty)
        let fresh: JSON = ["generation": renewed, "online": [123456], "offline": [Int]()]
        watch.apply(fresh)
        XCTAssertEqual(watch.presence, [first.id: true])
        let disconnected = try XCTUnwrap(watch.setConnected(false))
        XCTAssertEqual((disconnected["devices"] as? [JSON])?.count, 0)
        watch.apply(fresh)
        XCTAssertTrue(watch.presence.isEmpty)
        let reconnected = try XCTUnwrap(watch.setConnected(true)?.int("generation"))
        XCTAssertNotEqual(renewed, reconnected)
        watch.apply(fresh)
        XCTAssertTrue(watch.presence.isEmpty)
        let cancel = try XCTUnwrap(watch.replace([]))
        XCTAssertEqual((cancel["devices"] as? [JSON])?.count, 0)
    }

    func testSeedIsOrdinaryAndEmptyListSurvivesRestart() throws {
        XCTAssertTrue(AppSettings(seed: "", fingerprint: "").relays.isEmpty)
        XCTAssertTrue(AppSettings(seed: home, fingerprint: "bad").relays.isEmpty)
        XCTAssertTrue(AppSettings(seed: "bad", fingerprint: a).relays.isEmpty)
        var settings = AppSettings(seed: " HOME.:04433 ", fingerprint: a.uppercased())
        XCTAssertEqual(settings.relays, [Relay(server: home, fingerprint: a, share: true)])
        XCTAssertEqual(settings.selectedServer, home)
        settings.removeRelay("HOME:04433")
        let empty = try JSONDecoder().decode(AppSettings.self, from: JSONEncoder().encode(settings))
        XCTAssertTrue(empty.relays.isEmpty)
        XCTAssertEqual(empty.selectedServer, "")
        XCTAssertEqual(empty.selectedRelay, Relay(server: ""))
        settings.setRelay(original: nil, address: home, fingerprint: "")
        XCTAssertEqual(settings.selectedRelay, Relay(server: home))
        XCTAssertFalse(settings.selectedRelay.share)
    }

    func testSelectionAndTrustAreIndependentOfSharing() throws {
        var original = AppSettings(seed: home, fingerprint: "")
        original.learnTrust(home, fp: a)
        XCTAssertEqual(original.selectedRelay.server, home)
        var settings = original
        settings.setRelay(original: nil, address: " \(work) ", fingerprint: "", name: " Work ")
        let added = settings.selectedRelay
        XCTAssertEqual(added.server, work)
        XCTAssertEqual(added.label, "Work")
        XCTAssertFalse(added.share)
        XCTAssertTrue(added.trustJson is NSNull)
        settings.learnTrust(work, fp: b)
        settings.learnTrust(work, fp: a)
        XCTAssertFalse(added.needsRestart(settings.selectedRelay))
        settings.setRelay(original: work, address: work, fingerprint: "", name: "Office")
        XCTAssertEqual(settings.relay(home), original.selectedRelay)
        XCTAssertEqual((settings.relay(home)?.trustJson as? [String: String])?["fp"], a)
        XCTAssertEqual((settings.selectedRelay.trustJson as? [String: String])?["fp"], b)
        XCTAssertEqual(try JSONDecoder().decode(AppSettings.self, from: JSONEncoder().encode(settings)), settings)
        settings.selectedServer = home
        XCTAssertEqual(settings.selectedRelay, original.selectedRelay)
        settings.selectedServer = work
        var movedHost = settings
        movedHost.setRelay(original: home, address: "new:4433", fingerprint: "")
        XCTAssertNil(movedHost.relay(home))
        XCTAssertEqual(movedHost.relay("new:4433"), Relay(server: "new:4433"))
        XCTAssertEqual(movedHost.selectedRelay, settings.selectedRelay)

        let learned = settings.selectedRelay
        settings.setRelay(original: work, address: work, fingerprint: "", forget: true)
        XCTAssertTrue(learned.needsRestart(settings.selectedRelay))
        XCTAssertNil(settings.selectedRelay.remembered)
        settings.setRelay(original: work, address: work, fingerprint: Array(repeating: "AB", count: 32).joined(separator: ":"))
        settings.learnTrust(work, fp: b)
        XCTAssertEqual(settings.selectedRelay.fingerprint, a)
        XCTAssertTrue(settings.selectedRelay.trustJson is NSNull)
        settings.setRelay(original: work, address: work, fingerprint: "")
        XCTAssertEqual(settings.selectedRelay.remembered, a)
        settings.setRelay(original: work, address: "[::1]:4433", fingerprint: "")
        XCTAssertEqual(settings.selectedRelay.server, "[::1]:4433")
        XCTAssertNil(settings.selectedRelay.remembered)
        settings.removeRelay("[::1]:4433")
        settings.learnTrust("[::1]:4433", fp: b)
        XCTAssertEqual(settings, original)
    }

    func testRejectDuplicatesInvalidAndDamagedServers() throws {
        var settings = AppSettings(seed: home, fingerprint: "")
        settings.setRelay(original: nil, address: work, fingerprint: "")
        let original = settings
        for address in [" HOME.:04433", "Work:4433", "r:0", "r:+80", "a b:1", "2001:db8::1:123", "no-port",
                        "bad:65536", "one..two:1", "-bad:1", "https://relay:443", "127.0.0.256:1", "01.0.0.1:1", "123:4",
                        "[bad]:22", "[]:1", "[::1%en0]:1", "[::1%]:1", "[::1%2%3]:1"] {
            settings.setRelay(original: nil, address: address, fingerprint: "")
        }
        settings.setRelay(original: home, address: work, fingerprint: "")
        settings.setRelay(original: work, address: home, fingerprint: "")
        settings.setRelay(original: nil, address: "other:4433", fingerprint: "ab")
        settings.setRelay(original: nil, address: "other:4433", fingerprint: "::")
        settings.setRelay(original: nil, address: "other:4433", fingerprint: "", name: "bad\nname")
        XCTAssertEqual(settings, original)
        settings.relays[1].remembered = "bad"
        let repaired = try JSONDecoder().decode(AppSettings.self, from: JSONEncoder().encode(settings))
        XCTAssertEqual(repaired.relays, [Relay(server: home, share: true)])
        XCTAssertEqual(repaired.selectedRelay.server, home)
    }

    func testCanonicalAddressesAndLimitIncludeSeed() throws {
        XCTAssertEqual(Relay.maxRelays, 16)
        let ipv6 = "[2001:db8::1]:40"
        XCTAssertEqual(Relay.canonicalAddress(" [2001:DB8:0:0:0:0:0:1]:040 "), ipv6)
        XCTAssertEqual(Relay.canonicalAddress("[fe80::1%02]:10"), "[fe80::1%2]:10")
        XCTAssertEqual(Relay.canonicalAddress("[::ffff:7f00:1]:1"), Relay.canonicalAddress("[::ffff:127.0.0.1]:1"))
        XCTAssertEqual(Relay.canonicalAddress("127.0.0.1:00080"), "127.0.0.1:80")
        var settings = AppSettings(seed: ipv6, fingerprint: "")
        settings.setRelay(original: nil, address: "[2001:0db8:0:0::1]:040", fingerprint: b)
        XCTAssertEqual(settings.relays, [Relay(server: ipv6, share: true)])
        for i in 1...16 { settings.setRelay(original: nil, address: "test:\(i)", fingerprint: "") }
        XCTAssertEqual(settings.relays.count, 16)
        XCTAssertEqual(settings.selectedServer, "test:15")
        settings.selectedServer = " TEST.:0015 "
        XCTAssertEqual(settings.selectedServer, "test:15")
        settings.setRelay(original: "test:5", address: "EDITED:05", fingerprint: "")
        XCTAssertEqual(settings.relays[5].server, "edited:5")
        XCTAssertEqual(settings.selectedServer, "test:15")
        settings.relays.insert(Relay(server: "TEST:001", fingerprint: b, share: true), at: 2)
        settings.relays.append(Relay(server: work, share: true))
        let saved = try JSONDecoder().decode(AppSettings.self, from: JSONEncoder().encode(settings))
        XCTAssertEqual(saved.relays.count, 16)
        XCTAssertEqual(saved.relay("test:1"), Relay(server: "test:1"))
        XCTAssertNil(saved.relay(work))
    }

    func testDevicesWithoutAServerAreIgnoredWithoutRewritingTheFile() throws {
        let file = "devices-\(UUID().uuidString).json"
        defer { SharedStore.remove(file) }
        let desk = SavedDevice(code: "123456", name: "Desk", resume: "token1", server: home)
        let record = try XCTUnwrap(Json.parse(Json.encode(desk)))
        var missing = record
        missing.removeValue(forKey: "server")
        var blank = missing
        blank["server"] = " "
        SharedStore.writeRaw(file, [missing, blank, record])
        let before = try Data(contentsOf: SharedStore.url(file))
        XCTAssertEqual(DeviceStore(file: file).list, [desk])
        XCTAssertEqual(try Data(contentsOf: SharedStore.url(file)), before)
    }

    func testSameCodesKeepSeparateCredentialsAndPreferences() throws {
        let file = "devices-\(UUID().uuidString).json"
        defer { SharedStore.remove(file) }
        let code = "123456"
        let desk = SavedDevice(code: code, name: "Desk", resume: "token1", hostKey: "key1", server: home)
        SharedStore.write(file, [desk])
        let store = DeviceStore(file: file)
        XCTAssertEqual(store.get(deviceKey(home, code)), desk)
        XCTAssertTrue(store.devices(on: work).isEmpty)
        store.connected(server: work, code: code, name: "Laptop", os: "macOS", resume: "token2", hostKey: "key2")
        let workId = deviceKey(work, code)
        store.rename(workId, to: "Office")
        store.setAutoPrivacy(workId, on: true)
        store.setAutoHostMute(workId, on: true)
        store.connected(server: home, code: code, name: "", os: "", resume: "renewed", hostKey: nil)
        let saved = DeviceStore(file: file)
        XCTAssertEqual(saved.get(desk.id)?.resume, "renewed")
        XCTAssertEqual(saved.get(desk.id)?.hostKey, "key1")
        XCTAssertEqual(saved.get(desk.id)?.autoPrivacy, false)
        let laptop = try XCTUnwrap(saved.get(workId))
        XCTAssertEqual(laptop.title, "Office")
        XCTAssertEqual(laptop.hostKey, "key2")
        XCTAssertEqual(laptop.resume, "token2")
        XCTAssertEqual(laptop.autoPrivacy, true)
        XCTAssertEqual(laptop.autoHostMute, true)
        saved.remove(desk.id)
        XCTAssertTrue(saved.devices(on: home).isEmpty)
        saved.restore(desk)
        XCTAssertEqual(saved.devices(on: work), [laptop])
        XCTAssertEqual(saved.devices(on: home), [desk])
        saved.connected(server: home, code: code, name: "Replacement", os: "", resume: "fresh", hostKey: "new")
        saved.restore(desk)
        XCTAssertEqual(DeviceStore(file: file).get(desk.id)?.hostKey, "new")
    }

    func testFailedDeviceDeletionRetriesTheCurrentList() throws {
        let file = "devices-\(UUID().uuidString).json"
        defer { SharedStore.remove(file) }
        let store = DeviceStore(file: file)
        try FileManager.default.createDirectory(at: SharedStore.url(file), withIntermediateDirectories: false)
        store.connected(server: home, code: "123456", name: "Desk", os: "Windows", resume: "", hostKey: nil)
        store.clear()
        XCTAssertTrue(store.unsaved)
        SharedStore.remove(file)
        store.retrySave()
        XCTAssertFalse(store.unsaved)
        let list = try XCTUnwrap(try SharedStore.existing(file, as: [SavedDevice].self))
        XCTAssertTrue(list.isEmpty)
    }
}
