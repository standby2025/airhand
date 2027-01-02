import XCTest
@testable import Airhand

final class TerminalRestorationTests: XCTestCase {
    private let empty: JSON = ["terminals": [JSON]()]

    func testInterruptedOpenNeverCreatesOrStealsAnotherTabsShell() {
        var initial = TerminalSession.InitialTerminals()
        _ = initial.accept(empty)
        let offered: JSON = ["terminals": [["token": "a"], ["token": "b"]]]
        XCTAssertNil(initial.recover(empty, known: [], pending: 1))
        XCTAssertNil(initial.recover(offered, known: [], pending: 1))
        XCTAssertNil(initial.recover(offered, known: ["a"], pending: 2))
        XCTAssertEqual(initial.recover(offered, known: ["a"], pending: 1), "b")
    }

    func testRestartingUsesTheNewRemoteNumberUnlessRenamed() {
        var title = TerminalSession.TabTitle(id: 1)
        title.number = 8
        XCTAssertEqual(title.text, "#8")
        title.number = nil
        XCTAssertEqual(title.text, "#1")
        title.custom = "#8"
        title.number = 9
        XCTAssertEqual(title.text, "#8")
        title.custom = nil
        XCTAssertEqual(title.text, "#9")
    }

    func testReconnectBeforeOrDuringOpenUsesTheAcceptedList() {
        var initial = TerminalSession.InitialTerminals()
        XCTAssertFalse(initial.shouldReopen(0))
        let tokens = initial.accept(["terminals": [["token": "a"], ["token": "b"], ["token": "c"]]])
        // The connection can disappear before any tab, or between two tabs.
        for opened in 0...2 {
            XCTAssertTrue(initial.shouldReopen(opened))
            XCTAssertNil(initial.accept(empty))
            XCTAssertNil(initial.timeout())
            XCTAssertEqual(tokens, ["a", "b", "c"])
        }
    }

    func testOnlyAnAcceptedEmptyListCanStartFreshBeforeTheFirstOpen() {
        var initial = TerminalSession.InitialTerminals()
        XCTAssertEqual(initial.accept(empty), [nil])
        XCTAssertTrue(initial.shouldReopen(0))
        var timedOut = TerminalSession.InitialTerminals()
        _ = timedOut.timeout()
        XCTAssertFalse(timedOut.shouldReopen(0))
        XCTAssertTrue(timedOut.shouldReopen(1)) // A later manual restart.
    }
}
