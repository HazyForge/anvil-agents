import Foundation
import Observation

/// Observable Pause All state for the whole app. The daemon is the source of truth: this follows
/// its live events and never assumes an action succeeded.
@Observable
@MainActor
final class GlobalPauseStore {
    enum Activity: Equatable, Sendable {
        case pausing
        case resuming
    }

    private(set) var state: GlobalPauseState? = nil
    private(set) var activity: Activity? = nil
    private(set) var isOnline: Bool = false
    var error: String? = nil

    /// Drives the "Pause all work?" prompt from any screen.
    var showPausePrompt: Bool = false
    var reasonDraft: String = ""

    /// Reports a short result once an action finishes.
    @ObservationIgnored var onResult: ((String) -> Void)? = nil
    @ObservationIgnored private var client: GlobalPauseClient? = nil
    @ObservationIgnored private var followTask: Task<Void, Never>? = nil
    @ObservationIgnored private var revision: UInt64 = 0
    @ObservationIgnored private var session: UInt64 = 0

    var isPaused: Bool { state?.globalPaused ?? false }
    var canAct: Bool { isOnline && activity == nil }

    // MARK: - Connection

    /// Follow the given daemon, restarting cleanly when the endpoint or token changes.
    func connect(baseURL: String, bearerToken: String) {
        let next = GlobalPauseClient(baseURL: baseURL, bearerToken: bearerToken)
        if next != client {
            state = nil
            error = nil
            activity = nil
            session &+= 1
        }
        client = next
        isOnline = true
        followTask?.cancel()
        followTask = Task { [weak self] in
            var delay: Double = 2
            while !Task.isCancelled {
                let startedAt = Date()
                try? await next.followChanges(
                    onReady: { [weak self] in await self?.refresh() },
                    onChange: { [weak self] state in await self?.receive(state, from: next) }
                )
                if Task.isCancelled { return }
                // Still read the state when live updates are unavailable.
                await self?.refresh()
                delay = Date().timeIntervalSince(startedAt) > 30 ? 2 : min(delay * 2, 30)
                try? await Task.sleep(for: .seconds(delay))
            }
        }
    }

    /// The daemon is unreachable: keep the last known state visible but stop offering actions.
    func disconnect() {
        followTask?.cancel()
        followTask = nil
        isOnline = false
    }

    func reset() {
        disconnect()
        client = nil
        session &+= 1
        state = nil
        activity = nil
        error = nil
        showPausePrompt = false
        reasonDraft = ""
    }

    private func receive(_ next: GlobalPauseState, from source: GlobalPauseClient) {
        guard source == client else { return }
        revision &+= 1
        if state != next { state = next }
    }

    func refresh() async {
        guard let client else { return }
        let seen = revision
        guard let fresh = try? await client.fetchState() else { return }
        // A live change that arrived meanwhile is newer than this read.
        guard revision == seen else { return }
        receive(fresh, from: client)
    }

    // MARK: - Actions

    func askToPause() {
        guard canAct, !isPaused else { return }
        error = nil
        reasonDraft = ""
        showPausePrompt = true
    }

    func pauseAll() {
        let reason = reasonDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        perform(.pausing, failure: "Could not finish pausing") { client in
            Self.describePause(try await client.pauseAll(reason: reason.isEmpty ? nil : reason))
        }
    }

    func resumeAll() {
        perform(.resuming, failure: "Could not resume") { client in
            Self.describeResume(try await client.resumeAll())
        }
    }

    private func perform(
        _ kind: Activity,
        failure: String,
        _ action: @escaping @Sendable (GlobalPauseClient) async throws -> String
    ) {
        guard let client, canAct else { return }
        activity = kind
        error = nil
        let session = self.session
        Task {
            var message: String? = nil
            var problem: String? = nil
            do {
                message = try await action(client)
            } catch {
                problem = "\(failure): \(error.localizedDescription)"
            }
            guard session == self.session else { return }
            // Read back rather than trust the response: another client may have acted since.
            await refresh()
            guard session == self.session else { return }
            activity = nil
            error = problem
            if let message { onResult?(message) }
        }
    }

    // MARK: - Copy

    nonisolated static func describePause(_ result: GlobalPauseActionResult) -> String {
        guard result.changed else { return "Everything was already paused." }
        var parts: [String] = []
        if result.activeBuildersAborted > 0 {
            parts.append("stopped \(count(result.activeBuildersAborted, "builder"))")
        }
        if result.workItemsRequeued > 0 {
            parts.append("returned \(count(result.workItemsRequeued, "work item")) to the queue")
        }
        return parts.isEmpty ? "All work paused." : "All work paused: \(parts.joined(separator: ", "))."
    }

    nonisolated static func describeResume(_ result: GlobalPauseActionResult) -> String {
        guard result.changed else { return "Everything was already running." }
        let resumed = "Resumed \(count(result.projectsResumed, "project"))."
        guard result.projectsKeptPaused > 0 else { return resumed }
        return "\(resumed) \(count(result.projectsKeptPaused, "project")) stayed paused, as before."
    }

    private nonisolated static func count(_ n: Int, _ noun: String) -> String {
        "\(n) \(noun)\(n == 1 ? "" : "s")"
    }
}
