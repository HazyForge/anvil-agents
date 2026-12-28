import AVFoundation
import Foundation
import Observation

/// `@Observable` state backing inline chat Artifact Gallery cards, the cross-project Artifacts
/// browser sheet, and the native AVKit player sheet with automatic database read-tracking.
@Observable
@MainActor
final class ArtifactStore {
    private(set) var artifacts: [MobileProjectArtifact] = []
    private(set) var unreadCount: Int = 0
    private(set) var viewedAtByKey: [String: String] = [:]
    private(set) var viewCountByKey: [String: UInt64] = [:]
    private(set) var isLoading: Bool = false
    private(set) var errorMessage: String? = nil

    var showBrowserSheet: Bool = false
    var activeArtifact: ActiveMobileArtifact? = nil

    @ObservationIgnored private var client: ArtifactClient? = nil

    static func key(projectId: String, artifactId: String) -> String {
        "\(projectId)/\(artifactId)"
    }

    func connect(baseURL: String, bearerToken: String) {
        let next = ArtifactClient(baseURL: baseURL, bearerToken: bearerToken)
        let changed = next != client
        client = next
        if changed {
            Task { await refresh() }
        }
    }

    func disconnect() {
        client = nil
    }

    func reset() {
        client = nil
        artifacts = []
        unreadCount = 0
        viewedAtByKey = [:]
        viewCountByKey = [:]
        isLoading = false
        errorMessage = nil
        showBrowserSheet = false
        activeArtifact = nil
    }

    func resolvedViewedAt(
        projectId: String,
        artifactId: String,
        fallback: String?
    ) -> String? {
        if let live = viewedAtByKey[Self.key(projectId: projectId, artifactId: artifactId)],
           !live.isEmpty {
            return live
        }
        return (fallback?.isEmpty == false) ? fallback : nil
    }

    func isViewed(
        projectId: String,
        artifactId: String,
        fallback: String?
    ) -> Bool {
        resolvedViewedAt(projectId: projectId, artifactId: artifactId, fallback: fallback) != nil
    }

    func makeStreamingAsset(projectId: String, artifactId: String) -> AVURLAsset? {
        client?.makeStreamingAsset(projectId: projectId, artifactId: artifactId)
    }

    func fetchData(projectId: String, artifactId: String) async throws -> Data {
        guard let client else {
            throw ArtifactClientError(message: "Not connected to daemon.")
        }
        return try await client.fetchData(projectId: projectId, artifactId: artifactId)
    }

    func refresh(projectId: String? = nil) async {
        guard let client else { return }
        isLoading = true
        errorMessage = nil
        defer { isLoading = false }
        do {
            let res = try await client.listArtifacts(projectId: projectId, unreadOnly: false, limit: 80)
            artifacts = res.artifacts
            unreadCount = res.unreadCount ?? res.artifacts.filter { !$0.isViewed }.count
            for item in res.artifacts {
                let k = Self.key(projectId: item.projectId, artifactId: item.id)
                if let ts = item.viewedAt, !ts.isEmpty {
                    viewedAtByKey[k] = ts
                }
                if let vc = item.viewCount {
                    viewCountByKey[k] = vc
                }
            }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func openArtifact(_ item: MobileArtifactItem) {
        let k = Self.key(projectId: item.projectId, artifactId: item.artifactId)
        activeArtifact = ActiveMobileArtifact(
            projectId: item.projectId,
            artifactId: item.artifactId,
            title: item.title,
            caption: item.caption,
            kind: item.artifactKind,
            mimeType: item.mimeType,
            sizeBytes: item.sizeBytes,
            durationMs: item.durationMs,
            viewedAt: viewedAtByKey[k] ?? item.viewedAt,
            viewCount: viewCountByKey[k] ?? item.viewCount
        )
        Task { await markViewed(projectId: item.projectId, artifactId: item.artifactId) }
    }

    func openArtifact(_ item: MobileProjectArtifact) {
        let k = Self.key(projectId: item.projectId, artifactId: item.id)
        activeArtifact = ActiveMobileArtifact(
            projectId: item.projectId,
            artifactId: item.id,
            title: item.title,
            caption: item.caption,
            kind: item.kind,
            mimeType: item.mimeType,
            sizeBytes: item.sizeBytes,
            durationMs: item.durationMs,
            viewedAt: viewedAtByKey[k] ?? item.viewedAt,
            viewCount: viewCountByKey[k] ?? (item.viewCount ?? 0)
        )
        Task { await markViewed(projectId: item.projectId, artifactId: item.id) }
    }

    /// Calls `POST /v1/artifacts/{project_id}/{artifact_id}/viewed` so the artifact database
    /// records `viewed_at`, `last_viewed_at`, and `view_count`, and immediately updates local UI.
    func markViewed(projectId: String, artifactId: String) async {
        guard let client else { return }
        do {
            let updated = try await client.markViewed(projectId: projectId, artifactId: artifactId)
            let k = Self.key(projectId: projectId, artifactId: artifactId)
            if let ts = updated.viewedAt, !ts.isEmpty {
                viewedAtByKey[k] = ts
            }
            if let vc = updated.viewCount {
                viewCountByKey[k] = vc
            }
            if let idx = artifacts.firstIndex(where: { $0.id == artifactId && $0.projectId == projectId }) {
                artifacts[idx] = updated
            }
            unreadCount = artifacts.filter { !isViewed(projectId: $0.projectId, artifactId: $0.id, fallback: $0.viewedAt) }.count
            if var active = activeArtifact, active.projectId == projectId, active.artifactId == artifactId {
                active.viewedAt = updated.viewedAt
                active.viewCount = updated.viewCount ?? (active.viewCount + 1)
                activeArtifact = active
            }
        } catch {
            // Keep playback open even if the read-tracking call experiences a transient hiccup.
        }
    }
}
