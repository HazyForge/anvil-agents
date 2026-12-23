import XCTest
@testable import AnvilAgents

final class GlobalPauseClientTests: XCTestCase {
    func testDecodesDaemonState() throws {
        let json = #"{"global_paused":true,"paused_at":"2026-12-22T21:14:05.123456789Z","reason":"demo","prior_project_paused":{"a":true,"b":false}}"#
        let state = try JSONDecoder().decode(GlobalPauseState.self, from: Data(json.utf8))
        XCTAssertTrue(state.globalPaused)
        XCTAssertNotNil(state.pausedAt)
        XCTAssertEqual(state.reason, "demo")
        XCTAssertEqual(state.projectsStayingPaused, 1)

        let running = try JSONDecoder().decode(GlobalPauseState.self, from: Data(#"{"global_paused":false}"#.utf8))
        XCTAssertEqual(running, GlobalPauseState())
    }

    func testParsesOnlyRelevantFrames() {
        let changed = #"{"frame":"event","envelope":{"topic":"cluster","event":{"event":"global_pause_changed","state":{"global_paused":true}}}}"#
        guard case .paused(let state) = GlobalPauseClient.parseFrame(changed) else {
            return XCTFail("expected a pause change")
        }
        XCTAssertTrue(state.globalPaused)

        let peer = #"{"frame":"event","envelope":{"event":{"event":"peer_status_changed","peer":{}}}}"#
        XCTAssertEqual(GlobalPauseClient.parseFrame(peer), .other)
        XCTAssertEqual(GlobalPauseClient.parseFrame("not json"), .other)

        let denied = #"{"frame":"response","request_id":"x","ok":false,"error":{"code":"unauthorized","message":"nope"}}"#
        XCTAssertEqual(GlobalPauseClient.parseFrame(denied), .rejected("nope"))
    }
}
