import XCTest
@testable import AnvilAgents

final class BrowserHandoffClientTests: XCTestCase {
    func testDecodesHarnessAuthSessionAndRedactsLoopbackURL() throws {
        let json = """
        {
          "session_id": "brw-auth-1",
          "node_id": "node-arch",
          "node_label": "archlinux",
          "backend": "cua_driver",
          "title": "Sign in to Codex on archlinux",
          "reason": "Complete sign-in",
          "oauth_url": "https://auth.openai.com/oauth/authorize?client_id=abc",
          "callback_port": 1455,
          "profile": "auth-codex",
          "interactive_stream": true,
          "status": "waiting_for_user",
          "harness": "codex",
          "auth_status": "awaiting_user",
          "device_code": "ABCD-12345"
        }
        """
        let session = try JSONDecoder().decode(MobileBrowserHandoffSession.self, from: Data(json.utf8))
        XCTAssertEqual(session.harness, "codex")
        XCTAssertEqual(session.callbackPort, 1455)
        XCTAssertEqual(session.deviceCode, "ABCD-12345")
        XCTAssertTrue(session.isWaiting)

        XCTAssertEqual(
            BrowserHandoffClient.redactDisplayURL("http://127.0.0.1:1455/auth/callback?code=secret&state=xyz"),
            "http://127.0.0.1:1455/auth/callback?[redacted]"
        )
    }

    func testParsesBrowserHandoffUpdatedFrame() {
        let frame = #"{"frame":"event","envelope":{"topic":"cluster","event":{"event":"browser_handoff_updated","session":{"session_id":"brw-auth-2","node_id":"n1","node_label":"local","status":"completed","auth_status":"verified","harness":"claude"}}}}"#
        guard case .updated(let session) = BrowserHandoffClient.parseFrame(frame) else {
            return XCTFail("expected browser_handoff_updated event")
        }
        XCTAssertEqual(session.sessionId, "brw-auth-2")
        XCTAssertTrue(session.isVerified)
        XCTAssertEqual(BrowserHandoffClient.parseFrame("bad"), .other)
    }
}
