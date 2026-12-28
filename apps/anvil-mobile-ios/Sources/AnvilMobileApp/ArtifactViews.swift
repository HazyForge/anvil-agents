import AVKit
import SwiftUI
import UIKit

/// Inline Chat card rendering an `ArtifactGallery` with tap-to-play video/image previews
/// and live database-backed "New" vs "Viewed" read badges.
struct ArtifactGalleryCardView: View {
    let gallery: MobileArtifactGallery
    let artifactStore: ArtifactStore

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "film.stack")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.orange)
                Text(gallery.projectId)
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(.orange)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(Color.orange.opacity(0.16), in: Capsule())
                Spacer()
                Text("\(gallery.artifacts.count) item\(gallery.artifacts.count == 1 ? "" : "s")")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            Text(gallery.title)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.primary)

            if let summary = gallery.summary, !summary.isEmpty {
                Text(summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            VStack(spacing: 6) {
                ForEach(gallery.artifacts, id: \.artifactId) { item in
                    let isRead = artifactStore.isViewed(
                        projectId: item.projectId,
                        artifactId: item.artifactId,
                        fallback: item.viewedAt
                    )
                    Button {
                        artifactStore.openArtifact(item)
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: artifactSymbol(kind: item.artifactKind, mime: item.mimeType))
                                .font(.title3)
                                .foregroundStyle(isRead ? .secondary : .orange)
                                .frame(width: 30)

                            VStack(alignment: .leading, spacing: 2) {
                                Text(item.title)
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(.primary)
                                    .lineLimit(1)
                                HStack(spacing: 6) {
                                    Text(formatArtifactMeta(sizeBytes: item.sizeBytes, durationMs: item.durationMs, kind: item.artifactKind))
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }

                            Spacer(minLength: 6)

                            ArtifactReadBadge(isViewed: isRead)

                            Image(systemName: item.artifactKind == "video" ? "play.circle.fill" : "chevron.right")
                                .font(item.artifactKind == "video" ? .title3 : .caption.weight(.bold))
                                .foregroundStyle(isRead ? .secondary : .orange)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(isRead ? Color.white.opacity(0.08) : Color.orange.opacity(0.4), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(10)
        .background(Color.black.opacity(0.28), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(Color.white.opacity(0.10), lineWidth: 1)
        )
    }
}

private struct ArtifactReadBadge: View {
    let isViewed: Bool

    var body: some View {
        Text(isViewed ? "Viewed" : "New")
            .font(.caption2.weight(.bold))
            .foregroundStyle(isViewed ? Color.green : Color.black)
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(isViewed ? Color.green.opacity(0.16) : Color.orange, in: Capsule())
    }
}

/// Native streaming media viewer sheet (`AVKit` byte-range streaming for video/audio,
/// authenticated image fetch for screenshots/images) that records read state on open.
struct ArtifactPlayerSheetView: View {
    let artifactStore: ArtifactStore
    let artifact: ActiveMobileArtifact

    @Environment(\.dismiss) private var dismiss
    @State private var player: AVPlayer? = nil
    @State private var loadedImage: UIImage? = nil
    @State private var isLoadingMedia: Bool = false
    @State private var loadError: String? = nil

    private var currentViewedAt: String? {
        artifactStore.resolvedViewedAt(
            projectId: artifact.projectId,
            artifactId: artifact.artifactId,
            fallback: artifact.viewedAt
        )
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 16) {
                mediaStage
                    .frame(maxWidth: .infinity)
                    .frame(minHeight: 240, maxHeight: 420)
                    .background(Color.black, in: RoundedRectangle(cornerRadius: 14))
                    .clipShape(RoundedRectangle(cornerRadius: 14))

                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        Text(artifact.projectId)
                            .font(.caption.weight(.bold))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Color.orange.opacity(0.15), in: Capsule())
                        ArtifactReadBadge(isViewed: currentViewedAt != nil)
                        Spacer()
                        Text(formatArtifactMeta(sizeBytes: artifact.sizeBytes, durationMs: artifact.durationMs, kind: artifact.kind))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    Text(artifact.title)
                        .font(.headline)
                        .foregroundStyle(.primary)

                    if let caption = artifact.caption, !caption.isEmpty {
                        Text(caption)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }

                    if let viewedAt = currentViewedAt {
                        Text("Marked viewed in database · \(viewedAt)")
                            .font(.caption2)
                            .foregroundStyle(.green)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                Spacer()
            }
            .padding(16)
            .navigationTitle("Artifact")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") { dismiss() }
                }
            }
            .task(id: artifact.id) {
                await artifactStore.markViewed(projectId: artifact.projectId, artifactId: artifact.artifactId)
                await prepareMedia()
            }
            .onDisappear {
                player?.pause()
                player = nil
            }
        }
    }

    @ViewBuilder
    private var mediaStage: some View {
        if artifact.isVideo || artifact.isAudio {
            if let player {
                VideoPlayer(player: player)
            } else if let loadError {
                errorPlaceholder(loadError)
            } else {
                ProgressView("Connecting stream…")
                    .tint(.orange)
            }
        } else if artifact.isImage {
            if let loadedImage {
                Image(uiImage: loadedImage)
                    .resizable()
                    .scaledToFit()
            } else if let loadError {
                errorPlaceholder(loadError)
            } else {
                ProgressView("Loading image…")
                    .tint(.orange)
            }
        } else {
            VStack(spacing: 10) {
                Image(systemName: "doc.fill")
                    .font(.largeTitle)
                    .foregroundStyle(.secondary)
                Text(artifact.mimeType)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func errorPlaceholder(_ message: String) -> some View {
        VStack(spacing: 10) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.title2)
                .foregroundStyle(.orange)
            Text(message)
                .font(.caption)
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 16)
            Button("Retry") {
                Task { await prepareMedia() }
            }
            .buttonStyle(.borderedProminent)
            .tint(.orange)
        }
    }

    private func prepareMedia() async {
        loadError = nil
        if artifact.isVideo || artifact.isAudio {
            guard let asset = artifactStore.makeStreamingAsset(
                projectId: artifact.projectId,
                artifactId: artifact.artifactId
            ) else {
                loadError = "Daemon stream URL is unavailable."
                return
            }
            let item = AVPlayerItem(asset: asset)
            let newPlayer = AVPlayer(playerItem: item)
            player = newPlayer
            newPlayer.play()
        } else if artifact.isImage {
            guard !isLoadingMedia else { return }
            isLoadingMedia = true
            defer { isLoadingMedia = false }
            do {
                let data = try await artifactStore.fetchData(
                    projectId: artifact.projectId,
                    artifactId: artifact.artifactId
                )
                guard let image = UIImage(data: data) else {
                    loadError = "Image data could not be decoded."
                    return
                }
                loadedImage = image
            } catch {
                loadError = error.localizedDescription
            }
        }
    }
}

/// Sheet listing all persisted artifacts across projects with unread/viewed state and tap-to-play.
struct ProjectArtifactsSheetView: View {
    let artifactStore: ArtifactStore

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Group {
                if artifactStore.isLoading && artifactStore.artifacts.isEmpty {
                    ProgressView("Loading artifacts…")
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else if let err = artifactStore.errorMessage, artifactStore.artifacts.isEmpty {
                    ContentUnavailableView(
                        "Unable to load artifacts",
                        systemImage: "wifi.exclamationmark",
                        description: Text(err)
                    )
                } else if artifactStore.artifacts.isEmpty {
                    ContentUnavailableView(
                        "No artifacts yet",
                        systemImage: "film.stack",
                        description: Text("Ask Anvil for a progress video or screenshot and it will show up here.")
                    )
                } else {
                    List(artifactStore.artifacts) { item in
                        let isRead = artifactStore.isViewed(
                            projectId: item.projectId,
                            artifactId: item.id,
                            fallback: item.viewedAt
                        )
                        Button {
                            dismiss()
                            artifactStore.openArtifact(item)
                        } label: {
                            HStack(spacing: 12) {
                                Image(systemName: artifactSymbol(kind: item.kind, mime: item.mimeType))
                                    .font(.title3)
                                    .foregroundStyle(isRead ? .secondary : .orange)
                                    .frame(width: 28)

                                VStack(alignment: .leading, spacing: 3) {
                                    Text(item.title)
                                        .font(.body.weight(.medium))
                                        .foregroundStyle(.primary)
                                        .lineLimit(1)
                                    Text("\(item.projectId) · \(formatArtifactMeta(sizeBytes: item.sizeBytes, durationMs: item.durationMs, kind: item.kind))")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                ArtifactReadBadge(isViewed: isRead)
                            }
                            .padding(.vertical, 2)
                        }
                        .buttonStyle(.plain)
                    }
                    .listStyle(.insetGrouped)
                    .refreshable {
                        await artifactStore.refresh()
                    }
                }
            }
            .navigationTitle("Artifacts")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        Task { await artifactStore.refresh() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") { dismiss() }
                }
            }
            .task {
                await artifactStore.refresh()
            }
        }
    }
}

private func artifactSymbol(kind: String, mime: String) -> String {
    let k = kind.lowercased()
    let m = mime.lowercased()
    if k == "video" || m.hasPrefix("video/") { return "film.fill" }
    if k == "audio" || m.hasPrefix("audio/") { return "waveform" }
    if k == "image" || m.hasPrefix("image/") { return "photo.fill" }
    return "doc.fill"
}

private func formatArtifactMeta(sizeBytes: UInt64, durationMs: UInt64?, kind: String) -> String {
    var parts: [String] = []
    if let ms = durationMs, ms > 0 {
        let totalSecs = ms / 1000
        let mins = totalSecs / 60
        let secs = totalSecs % 60
        parts.append(String(format: "%d:%02d", mins, secs))
    } else if !kind.isEmpty {
        parts.append(kind.capitalized)
    }
    if sizeBytes > 0 {
        parts.append(ByteCountFormatter.string(fromByteCount: Int64(sizeBytes), countStyle: .file))
    }
    return parts.joined(separator: " · ")
}
