import AVFoundation
import Foundation

/// Metadata for a project artifact returned by `GET /v1/artifacts` and `POST .../viewed`.
struct MobileProjectArtifact: Identifiable, Equatable, Codable, Sendable {
    let id: String
    let projectId: String
    let title: String
    let caption: String?
    let kind: String
    let mimeType: String
    let sizeBytes: UInt64
    let durationMs: UInt64?
    let sourceKind: String?
    let viewedAt: String?
    let lastViewedAt: String?
    let viewCount: UInt64?
    let createdAt: String?
    let streamUrl: String?

    enum CodingKeys: String, CodingKey {
        case id
        case projectId = "project_id"
        case title
        case caption
        case kind
        case mimeType = "mime_type"
        case sizeBytes = "size_bytes"
        case durationMs = "duration_ms"
        case sourceKind = "source_kind"
        case viewedAt = "viewed_at"
        case lastViewedAt = "last_viewed_at"
        case viewCount = "view_count"
        case createdAt = "created_at"
        case streamUrl = "stream_url"
    }

    var isViewed: Bool {
        if let viewedAt, !viewedAt.isEmpty {
            return true
        }
        return false
    }
}

/// Lightweight descriptor passed to the native player sheet from either Chat cards or the browser sheet.
struct ActiveMobileArtifact: Identifiable, Equatable, Sendable {
    let projectId: String
    let artifactId: String
    let title: String
    let caption: String?
    let kind: String
    let mimeType: String
    let sizeBytes: UInt64
    let durationMs: UInt64?
    var viewedAt: String?
    var viewCount: UInt64

    var id: String { "\(projectId)/\(artifactId)" }

    var isVideo: Bool {
        kind == "video" || mimeType.lowercased().hasPrefix("video/")
    }

    var isAudio: Bool {
        kind == "audio" || mimeType.lowercased().hasPrefix("audio/")
    }

    var isImage: Bool {
        kind == "image" || mimeType.lowercased().hasPrefix("image/")
    }
}

struct ArtifactClientError: LocalizedError, Sendable {
    let message: String
    var errorDescription: String? { message }
}

/// Authenticated HTTP & AVURLAsset client for `/v1/artifacts/*` on `anvil-agentd`.
struct ArtifactClient: Equatable, Sendable {
    let baseURL: String
    let bearerToken: String

    struct ListResponse: Decodable, Sendable {
        let ok: Bool
        let artifacts: [MobileProjectArtifact]
        let unreadCount: Int?

        enum CodingKeys: String, CodingKey {
            case ok
            case artifacts
            case unreadCount = "unread_count"
        }
    }

    struct ViewedResponse: Decodable, Sendable {
        let ok: Bool
        let artifact: MobileProjectArtifact?
    }

    private struct ErrorBody: Decodable {
        let error: String
    }

    private var normalizedBase: String {
        baseURL.hasSuffix("/") ? String(baseURL.dropLast()) : baseURL
    }

    private func encodedPathSegment(_ raw: String) -> String {
        raw.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? raw
    }

    func contentURL(projectId: String, artifactId: String) -> URL? {
        let p = encodedPathSegment(projectId)
        let a = encodedPathSegment(artifactId)
        return URL(string: "\(normalizedBase)/v1/artifacts/\(p)/\(a)/content")
    }

    /// Creates an authenticated `AVURLAsset` so iOS `AVPlayer` streams via HTTP 206 byte ranges
    /// without embedding device bearer tokens in query parameters.
    func makeStreamingAsset(projectId: String, artifactId: String) -> AVURLAsset? {
        guard let url = contentURL(projectId: projectId, artifactId: artifactId) else {
            return nil
        }
        var options: [String: Any] = [:]
        if !bearerToken.isEmpty {
            options["AVURLAssetHTTPHeaderFieldsKey"] = [
                "Authorization": "Bearer \(bearerToken)"
            ]
        }
        return AVURLAsset(url: url, options: options)
    }

    func listArtifacts(
        projectId: String? = nil,
        unreadOnly: Bool = false,
        limit: Int = 60
    ) async throws -> ListResponse {
        var components = URLComponents(string: "\(normalizedBase)/v1/artifacts")
        var items: [URLQueryItem] = [
            URLQueryItem(name: "limit", value: String(limit))
        ]
        if let projectId, !projectId.isEmpty {
            items.append(URLQueryItem(name: "project_id", value: projectId))
        }
        if unreadOnly {
            items.append(URLQueryItem(name: "unread_only", value: "true"))
        }
        components?.queryItems = items
        guard let url = components?.url else {
            throw ArtifactClientError(message: "Invalid artifact endpoint URL.")
        }
        return try await send(url: url, method: "GET", timeout: 25)
    }

    func markViewed(projectId: String, artifactId: String) async throws -> MobileProjectArtifact {
        let p = encodedPathSegment(projectId)
        let a = encodedPathSegment(artifactId)
        guard let url = URL(string: "\(normalizedBase)/v1/artifacts/\(p)/\(a)/viewed") else {
            throw ArtifactClientError(message: "Invalid artifact URL.")
        }
        let resp: ViewedResponse = try await send(url: url, method: "POST", timeout: 20)
        guard let art = resp.artifact else {
            throw ArtifactClientError(message: "Daemon did not return updated artifact metadata.")
        }
        return art
    }

    func fetchData(projectId: String, artifactId: String) async throws -> Data {
        guard let url = contentURL(projectId: projectId, artifactId: artifactId) else {
            throw ArtifactClientError(message: "Invalid artifact media URL.")
        }
        var request = URLRequest(url: url, timeoutInterval: 60)
        request.httpMethod = "GET"
        request.cachePolicy = .reloadIgnoringLocalCacheData
        if !bearerToken.isEmpty {
            request.setValue("Bearer \(bearerToken)", forHTTPHeaderField: "Authorization")
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let detail = (try? JSONDecoder().decode(ErrorBody.self, from: data))?.error
            throw ArtifactClientError(message: detail ?? "Media request failed with HTTP \(status).")
        }
        return data
    }

    private func send<T: Decodable>(
        url: URL,
        method: String,
        timeout: TimeInterval
    ) async throws -> T {
        var request = URLRequest(url: url, timeoutInterval: timeout)
        request.httpMethod = method
        request.cachePolicy = .reloadIgnoringLocalCacheData
        if !bearerToken.isEmpty {
            request.setValue("Bearer \(bearerToken)", forHTTPHeaderField: "Authorization")
        }
        if method == "POST" {
            request.httpBody = Data("{}".utf8)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await URLSession.shared.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let detail = (try? JSONDecoder().decode(ErrorBody.self, from: data))?.error
            throw ArtifactClientError(message: detail ?? "Daemon returned HTTP \(status).")
        }
        return try JSONDecoder().decode(T.self, from: data)
    }
}
