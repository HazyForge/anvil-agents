import Foundation

/// Live Browser Handoff & Harness Auth session (`GET /v1/browser/handoffs`).
struct MobileBrowserHandoffSession: Decodable, Identifiable, Equatable, Sendable {
    var id: String { sessionId }
    let sessionId: String
    let nodeId: String
    let nodeLabel: String
    let projectId: String?
    let backend: String
    let title: String
    let reason: String
    let targetUrl: String?
    let currentUrl: String?
    let pageTitle: String?
    let oauthUrl: String?
    let callbackPort: Int?
    let profile: String
    let cdpPort: Int?
    let interactiveStream: Bool
    let status: String
    let completionNote: String?
    let harness: String?
    let authProvider: String?
    let authStatus: String?
    let deviceCode: String?
    let authError: String?
    let verifiedAt: String?
    let updatedAt: String?

    private enum CodingKeys: String, CodingKey {
        case sessionId = "session_id"
        case nodeId = "node_id"
        case nodeLabel = "node_label"
        case projectId = "project_id"
        case backend
        case title
        case reason
        case targetUrl = "target_url"
        case currentUrl = "current_url"
        case pageTitle = "page_title"
        case oauthUrl = "oauth_url"
        case callbackPort = "callback_port"
        case profile
        case cdpPort = "cdp_port"
        case interactiveStream = "interactive_stream"
        case status
        case completionNote = "completion_note"
        case harness
        case authProvider = "auth_provider"
        case authStatus = "auth_status"
        case deviceCode = "device_code"
        case authError = "auth_error"
        case verifiedAt = "verified_at"
        case updatedAt = "updated_at"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        sessionId = try c.decode(String.self, forKey: .sessionId)
        nodeId = try c.decode(String.self, forKey: .nodeId)
        nodeLabel = try c.decode(String.self, forKey: .nodeLabel)
        projectId = try c.decodeIfPresent(String.self, forKey: .projectId)
        backend = try c.decodeIfPresent(String.self, forKey: .backend) ?? "auto"
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? "Browser Handoff"
        reason = try c.decodeIfPresent(String.self, forKey: .reason) ?? ""
        targetUrl = try c.decodeIfPresent(String.self, forKey: .targetUrl)
        currentUrl = try c.decodeIfPresent(String.self, forKey: .currentUrl)
        pageTitle = try c.decodeIfPresent(String.self, forKey: .pageTitle)
        oauthUrl = try c.decodeIfPresent(String.self, forKey: .oauthUrl)
        callbackPort = try c.decodeIfPresent(Int.self, forKey: .callbackPort)
        profile = try c.decodeIfPresent(String.self, forKey: .profile) ?? "default"
        cdpPort = try c.decodeIfPresent(Int.self, forKey: .cdpPort)
        interactiveStream = try c.decodeIfPresent(Bool.self, forKey: .interactiveStream) ?? false
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "waiting_for_user"
        completionNote = try c.decodeIfPresent(String.self, forKey: .completionNote)
        harness = try c.decodeIfPresent(String.self, forKey: .harness)
        authProvider = try c.decodeIfPresent(String.self, forKey: .authProvider)
        authStatus = try c.decodeIfPresent(String.self, forKey: .authStatus)
        deviceCode = try c.decodeIfPresent(String.self, forKey: .deviceCode)
        authError = try c.decodeIfPresent(String.self, forKey: .authError)
        verifiedAt = try c.decodeIfPresent(String.self, forKey: .verifiedAt)
        updatedAt = try c.decodeIfPresent(String.self, forKey: .updatedAt)
    }

    var isWaiting: Bool { status == "waiting_for_user" }
    var isVerified: Bool { authStatus == "verified" }
}

/// Live CDP frame returned by `GET /v1/browser/handoffs/{id}/frame` or `POST .../input`.
struct MobileBrowserHandoffFrame: Decodable, Equatable, Sendable {
    let sessionId: String
    let mimeType: String
    let imageBase64: String
    let width: Int
    let height: Int
    let currentUrl: String?
    let pageTitle: String?
    let status: String
    let error: String?

    private enum CodingKeys: String, CodingKey {
        case sessionId = "session_id"
        case mimeType = "mime_type"
        case imageBase64 = "image_base64"
        case width
        case height
        case currentUrl = "current_url"
        case pageTitle = "page_title"
        case status
        case error
    }
}

/// Lightweight subscription quota status item (`GET /v1/quotas`) used to show one-click Sign In / Re-auth.
struct MobileSubscriptionAuthItem: Decodable, Identifiable, Equatable, Sendable {
    var id: String { "\(provider):\(sourceNode)" }
    let provider: String
    let displayName: String
    let sourceNode: String
    let status: String
    let error: String?
    let poolNote: String?

    private enum CodingKeys: String, CodingKey {
        case provider
        case displayName = "display_name"
        case sourceNode = "source_node"
        case status
        case error
        case poolNote = "pool_note"
    }

    var needsAuth: Bool {
        if status == "unconfigured" { return true }
        guard status == "error" else { return false }
        let hay = "\(error ?? "") \(poolNote ?? "")".lowercased()
        return ["auth", "login", "sign-in", "sign in", "401", "403", "oauth", "expired", "token"]
            .contains(where: { hay.contains($0) })
    }

    var loginTarget: (harness: String, provider: String?)? {
        let lower = provider.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "openai-codex" { return ("codex", nil) }
        if lower == "anthropic-claude" { return ("claude", nil) }
        if lower == "google-ai-ultra-external" { return ("pi", "google-ai-ultra") }
        if lower == "google-ai-ultra" || lower.hasPrefix("antigravity-") { return ("agy", nil) }
        if lower == "google-gemini-api" { return ("gemini", nil) }
        return nil
    }
}

struct MobileStartHarnessLoginRequest: Encodable, Equatable, Sendable {
    let harness: String
    let target_node: String?
    let provider: String?
    let device_auth: Bool
}

struct MobileBrowserHandoffError: LocalizedError, Equatable, Sendable {
    let message: String
    var errorDescription: String? { message }
}

/// Pure Swift HTTP + WebSocket client for `/v1/browser/handoffs*` and `/v1/quotas`.
struct BrowserHandoffClient: Equatable, Sendable {
    let baseURL: String
    let bearerToken: String

    private struct SessionsResp: Decodable {
        let sessions: [MobileBrowserHandoffSession]
    }

    private struct QuotasResp: Decodable {
        let subscriptions: [MobileSubscriptionAuthItem]
    }

    private struct AckResp: Decodable {
        let message: String
    }

    private struct RelayBody: Encodable {
        let callback_url: String
    }

    private struct CompleteBody: Encodable {
        let note: String?
    }

    private struct ErrorBody: Decodable {
        let error: String?
        let message: String?
    }

    func listSessions() async throws -> [MobileBrowserHandoffSession] {
        let resp: SessionsResp = try await send(path: "/v1/browser/handoffs", method: "GET", body: nil, timeout: 20)
        return resp.sessions
    }

    func fetchQuotas() async throws -> [MobileSubscriptionAuthItem] {
        let resp: QuotasResp = try await send(path: "/v1/quotas", method: "GET", body: nil, timeout: 30)
        return resp.subscriptions
    }

    func startHarnessLogin(_ req: MobileStartHarnessLoginRequest) async throws -> MobileBrowserHandoffSession {
        let body = try JSONEncoder().encode(req)
        return try await send(path: "/v1/browser/handoffs/login", method: "POST", body: body, timeout: 60)
    }

    func captureFrame(sessionId: String) async throws -> MobileBrowserHandoffFrame {
        let enc = Self.encodePathSegment(sessionId)
        return try await send(path: "/v1/browser/handoffs/\(enc)/frame", method: "GET", body: nil, timeout: 30)
    }

    func dispatchInput(sessionId: String, payload: [String: Any]) async throws -> MobileBrowserHandoffFrame {
        let enc = Self.encodePathSegment(sessionId)
        let body = try JSONSerialization.data(withJSONObject: payload)
        return try await send(path: "/v1/browser/handoffs/\(enc)/input", method: "POST", body: body, timeout: 30)
    }

    func relayOAuthCallback(sessionId: String, callbackURL: String) async throws -> String {
        let enc = Self.encodePathSegment(sessionId)
        let body = try JSONEncoder().encode(RelayBody(callback_url: callbackURL))
        let resp: AckResp = try await send(path: "/v1/browser/handoffs/\(enc)/relay-oauth", method: "POST", body: body, timeout: 45)
        return resp.message
    }

    func verifyAuth(sessionId: String) async throws -> MobileBrowserHandoffSession {
        let enc = Self.encodePathSegment(sessionId)
        return try await send(path: "/v1/browser/handoffs/\(enc)/verify", method: "POST", body: nil, timeout: 35)
    }

    func completeSession(sessionId: String, note: String? = nil) async throws -> MobileBrowserHandoffSession {
        let enc = Self.encodePathSegment(sessionId)
        let body = try JSONEncoder().encode(CompleteBody(note: note))
        return try await send(path: "/v1/browser/handoffs/\(enc)/complete", method: "POST", body: body, timeout: 35)
    }

    func closeSession(sessionId: String) async throws -> MobileBrowserHandoffSession {
        let enc = Self.encodePathSegment(sessionId)
        return try await send(path: "/v1/browser/handoffs/\(enc)/close", method: "POST", body: nil, timeout: 25)
    }

    private static func encodePathSegment(_ raw: String) -> String {
        raw.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? raw
    }

    /// Strips query strings and fragments on display URLs so OAuth codes/tokens never appear in UI text.
    static func redactDisplayURL(_ raw: String) -> String {
        guard let components = URLComponents(string: raw),
              let scheme = components.scheme,
              let host = components.host else {
            return raw.split(separator: "?", maxSplits: 1).first.map(String.init) ?? raw
        }
        let port = components.port.map { ":\($0)" } ?? ""
        let isLoopback = ["localhost", "127.0.0.1", "::1", "[::1]"].contains(host.lowercased())
        let suffix = (isLoopback && components.query != nil) ? "?[redacted]" : ""
        return "\(scheme)://\(host)\(port)\(components.path)\(suffix)"
    }

    private func send<T: Decodable>(
        path: String,
        method: String,
        body: Data?,
        timeout: TimeInterval
    ) async throws -> T {
        guard let url = URL(string: baseURL + path) else {
            throw MobileBrowserHandoffError(message: "The daemon address is not valid.")
        }
        var request = URLRequest(url: url, timeoutInterval: timeout)
        request.httpMethod = method
        request.cachePolicy = .reloadIgnoringLocalCacheData
        if !bearerToken.isEmpty {
            request.setValue("Bearer \(bearerToken)", forHTTPHeaderField: "Authorization")
        }
        if let body {
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let errBody = try? JSONDecoder().decode(ErrorBody.self, from: data)
            let detail = errBody?.error ?? errBody?.message
            throw MobileBrowserHandoffError(message: detail ?? "The daemon returned HTTP \(status).")
        }
        return try JSONDecoder().decode(T.self, from: data)
    }

    // MARK: - Live events

    func followUpdates(
        onReady: @Sendable () async -> Void,
        onSessionUpdated: @Sendable (MobileBrowserHandoffSession) async -> Void
    ) async throws {
        guard var components = URLComponents(string: baseURL + "/v1/ws") else {
            throw MobileBrowserHandoffError(message: "The daemon address is not valid.")
        }
        components.scheme = components.scheme == "https" ? "wss" : "ws"
        guard let url = components.url else {
            throw MobileBrowserHandoffError(message: "The daemon address is not valid.")
        }
        let socket = URLSession.shared.webSocketTask(with: url)
        socket.resume()
        try await withTaskCancellationHandler {
            defer { socket.cancel(with: .goingAway, reason: nil) }
            try await socket.send(.string(try Self.helloFrame(token: bearerToken)))
            var subscribed = false
            while !Task.isCancelled {
                guard case .string(let text) = try await socket.receive() else { continue }
                switch Self.parseFrame(text) {
                case .helloAck(let cursorJSON):
                    guard !subscribed else { continue }
                    subscribed = true
                    try await socket.send(.string(Self.subscribeFrame(cursorJSON: cursorJSON)))
                    await onReady()
                case .updated(let session):
                    await onSessionUpdated(session)
                case .rejected(let message):
                    throw MobileBrowserHandoffError(message: message)
                case .other:
                    continue
                }
            }
        } onCancel: {
            socket.cancel(with: .goingAway, reason: nil)
        }
    }

    enum Frame: Equatable {
        case helloAck(cursorJSON: String)
        case updated(MobileBrowserHandoffSession)
        case rejected(String)
        case other
    }

    static func parseFrame(_ text: String) -> Frame {
        struct EventFrame: Decodable {
            struct Envelope: Decodable {
                struct Event: Decodable { let session: MobileBrowserHandoffSession }
                let event: Event
            }
            let envelope: Envelope
        }
        let data = Data(text.utf8)
        guard let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let kind = root["frame"] as? String else {
            return .other
        }
        switch kind {
        case "hello_ack":
            guard let cursor = root["head_cursor"],
                  let raw = try? JSONSerialization.data(withJSONObject: cursor),
                  let cursorJSON = String(data: raw, encoding: .utf8) else {
                return .rejected("The daemon sent an unexpected greeting.")
            }
            return .helloAck(cursorJSON: cursorJSON)
        case "response" where root["ok"] as? Bool == false:
            let error = root["error"] as? [String: Any]
            return .rejected(error?["message"] as? String ?? "The daemon refused the connection.")
        case "event":
            let envelope = root["envelope"] as? [String: Any]
            let event = envelope?["event"] as? [String: Any]
            guard event?["event"] as? String == "browser_handoff_updated",
                  let frame = try? JSONDecoder().decode(EventFrame.self, from: data) else {
                return .other
            }
            return .updated(frame.envelope.event.session)
        default:
            return .other
        }
    }

    private static func helloFrame(token: String) throws -> String {
        struct Hello: Encodable {
            struct Client: Encodable {
                let client_id: String
                let surface = "mobile"
                let label = "Browser Handoff"
            }
            let request_id = "handoff-hello"
            let op = "hello"
            let protocol_version = 1
            let client: Client
            let token: String?
        }
        let hello = Hello(
            client: .init(client_id: "ios-handoff-\(UUID().uuidString.prefix(8))"),
            token: token.isEmpty ? nil : token
        )
        return String(decoding: try JSONEncoder().encode(hello), as: UTF8.self)
    }

    private static func subscribeFrame(cursorJSON: String) -> String {
        #"{"request_id":"handoff-sub","op":"subscribe","topics":["cluster"],"since":\#(cursorJSON)}"#
    }
}
