import Foundation

/// Daemon-wide Pause All state (`GET /v1/runtime/pause`), shared live by every client.
struct GlobalPauseState: Decodable, Equatable, Sendable {
    var globalPaused: Bool = false
    var pausedAt: Date? = nil
    var reason: String? = nil
    /// Each project's own pause setting from before Pause All; restored by Resume All.
    var priorProjectPaused: [String: Bool] = [:]

    private enum CodingKeys: String, CodingKey {
        case globalPaused = "global_paused"
        case pausedAt = "paused_at"
        case reason
        case priorProjectPaused = "prior_project_paused"
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        globalPaused = try c.decodeIfPresent(Bool.self, forKey: .globalPaused) ?? false
        pausedAt = try c.decodeIfPresent(String.self, forKey: .pausedAt).flatMap(Self.parseDate)
        reason = try c.decodeIfPresent(String.self, forKey: .reason)
        priorProjectPaused =
            try c.decodeIfPresent([String: Bool].self, forKey: .priorProjectPaused) ?? [:]
    }

    /// Projects that Resume All will leave paused.
    var projectsStayingPaused: Int {
        priorProjectPaused.values.filter { $0 }.count
    }

    /// The daemon sends nanosecond fractions, which `ISO8601DateFormatter` does not reliably accept.
    static func parseDate(_ raw: String) -> Date? {
        let whole = raw.replacingOccurrences(
            of: "\\.[0-9]+",
            with: "",
            options: .regularExpression
        )
        return ISO8601DateFormatter().date(from: whole)
    }
}

/// Outcome of `POST /v1/runtime/pause` and `POST /v1/runtime/resume`.
struct GlobalPauseActionResult: Decodable, Equatable, Sendable {
    let state: GlobalPauseState
    let changed: Bool
    let activeBuildersAborted: Int
    let workItemsRequeued: Int
    let projectsResumed: Int
    let projectsKeptPaused: Int

    private enum CodingKeys: String, CodingKey {
        case state
        case changed
        case activeBuildersAborted = "active_builders_aborted"
        case workItemsRequeued = "work_items_requeued"
        case projectsResumed = "projects_resumed"
        case projectsKeptPaused = "projects_kept_paused"
    }
}

struct GlobalPauseError: LocalizedError, Equatable, Sendable {
    let message: String
    var errorDescription: String? { message }
}

/// Talks to the daemon's Pause All endpoints and follows its live `global_pause_changed` events.
struct GlobalPauseClient: Equatable, Sendable {
    let baseURL: String
    let bearerToken: String

    private struct PauseBody: Encodable {
        let reason: String?
        let abort_active: Bool
    }

    private struct ErrorBody: Decodable {
        let error: String
    }

    func fetchState() async throws -> GlobalPauseState {
        try await send(path: "/v1/runtime/pause", method: "GET", body: nil, timeout: 20)
    }

    /// With `abortActive: false`, an already-active pause only has its reason updated.
    func pauseAll(reason: String?, abortActive: Bool = true) async throws -> GlobalPauseActionResult {
        let body = try JSONEncoder().encode(PauseBody(reason: reason, abort_active: abortActive))
        return try await send(path: "/v1/runtime/pause", method: "POST", body: body, timeout: 90)
    }

    func resumeAll() async throws -> GlobalPauseActionResult {
        try await send(path: "/v1/runtime/resume", method: "POST", body: nil, timeout: 90)
    }

    private func send<T: Decodable>(
        path: String,
        method: String,
        body: Data?,
        timeout: TimeInterval
    ) async throws -> T {
        guard let url = URL(string: baseURL + path) else {
            throw GlobalPauseError(message: "The daemon address is not valid.")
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
            let detail = (try? JSONDecoder().decode(ErrorBody.self, from: data))?.error
            throw GlobalPauseError(message: detail ?? "The daemon returned HTTP \(status).")
        }
        return try JSONDecoder().decode(T.self, from: data)
    }

    // MARK: - Live events

    /// Streams pause changes until the connection drops. `onReady` runs once the subscription
    /// request is on the wire, so a state read made there cannot miss a later change.
    func followChanges(
        onReady: @Sendable () async -> Void,
        onChange: @Sendable (GlobalPauseState) async -> Void
    ) async throws {
        guard var components = URLComponents(string: baseURL + "/v1/ws") else {
            throw GlobalPauseError(message: "The daemon address is not valid.")
        }
        components.scheme = components.scheme == "https" ? "wss" : "ws"
        guard let url = components.url else {
            throw GlobalPauseError(message: "The daemon address is not valid.")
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
                case .paused(let state):
                    await onChange(state)
                case .rejected(let message):
                    throw GlobalPauseError(message: message)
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
        case paused(GlobalPauseState)
        case rejected(String)
        case other
    }

    static func parseFrame(_ text: String) -> Frame {
        struct EventFrame: Decodable {
            struct Envelope: Decodable {
                struct Event: Decodable { let state: GlobalPauseState }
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
            guard event?["event"] as? String == "global_pause_changed",
                  let frame = try? JSONDecoder().decode(EventFrame.self, from: data) else {
                return .other
            }
            return .paused(frame.envelope.event.state)
        default:
            return .other
        }
    }

    private static func helloFrame(token: String) throws -> String {
        struct Hello: Encodable {
            struct Client: Encodable {
                let client_id: String
                let surface = "mobile"
                let label = "Pause status"
            }
            let request_id = "pause-hello"
            let op = "hello"
            let protocol_version = 1
            let client: Client
            let token: String?
        }
        let hello = Hello(
            client: .init(client_id: "ios-pause-\(UUID().uuidString.prefix(8))"),
            token: token.isEmpty ? nil : token
        )
        return String(decoding: try JSONEncoder().encode(hello), as: UTF8.self)
    }

    private static func subscribeFrame(cursorJSON: String) -> String {
        #"{"request_id":"pause-sub","op":"subscribe","topics":["cluster"],"since":\#(cursorJSON)}"#
    }
}
