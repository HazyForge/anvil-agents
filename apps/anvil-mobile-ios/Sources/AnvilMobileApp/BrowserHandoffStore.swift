import Foundation
import Observation

/// Observable Live Browser Handoff & Harness Sign-In state for iOS.
@Observable
@MainActor
final class BrowserHandoffStore {
    private(set) var sessions: [MobileBrowserHandoffSession] = []
    private(set) var quotaItems: [MobileSubscriptionAuthItem] = []
    private(set) var isOnline: Bool = false
    private(set) var busyLoginKey: String? = nil
    var activeSession: MobileBrowserHandoffSession? = nil
    var showAuthSheet: Bool = false
    var error: String? = nil

    @ObservationIgnored private var client: BrowserHandoffClient? = nil
    @ObservationIgnored private var followTask: Task<Void, Never>? = nil

    var waitingSessions: [MobileBrowserHandoffSession] {
        sessions.filter(\.isWaiting)
    }

    var authIssues: [MobileSubscriptionAuthItem] {
        quotaItems.filter { $0.needsAuth && $0.loginTarget != nil }
    }

    func connect(baseURL: String, bearerToken: String) {
        let next = BrowserHandoffClient(baseURL: baseURL, bearerToken: bearerToken)
        if next != client {
            sessions = []
            quotaItems = []
            activeSession = nil
            error = nil
        }
        client = next
        isOnline = true
        followTask?.cancel()
        followTask = Task { [weak self] in
            var delay: Double = 2
            while !Task.isCancelled {
                let startedAt = Date()
                try? await next.followUpdates(
                    onReady: { [weak self] in await self?.refreshAll() },
                    onSessionUpdated: { [weak self] session in await self?.receive(session, from: next) }
                )
                if Task.isCancelled { return }
                await self?.refreshAll()
                delay = Date().timeIntervalSince(startedAt) > 30 ? 2 : min(delay * 2, 30)
                try? await Task.sleep(for: .seconds(delay))
            }
        }
    }

    func disconnect() {
        followTask?.cancel()
        followTask = nil
        isOnline = false
    }

    func reset() {
        disconnect()
        client = nil
        sessions = []
        quotaItems = []
        activeSession = nil
        showAuthSheet = false
        busyLoginKey = nil
        error = nil
    }

    func refreshAll() async {
        guard let client else { return }
        if let list = try? await client.listSessions() {
            sessions = list
            if let current = activeSession,
               let updated = list.first(where: { $0.sessionId == current.sessionId }) {
                activeSession = updated
            }
        }
        if let quotas = try? await client.fetchQuotas() {
            quotaItems = quotas
        }
    }

    private func receive(_ session: MobileBrowserHandoffSession, from source: BrowserHandoffClient) {
        guard source == client else { return }
        upsert(session)
        if session.isVerified {
            Task { await refreshAll() }
        }
    }

    private func upsert(_ session: MobileBrowserHandoffSession) {
        if let idx = sessions.firstIndex(where: { $0.sessionId == session.sessionId }) {
            sessions[idx] = session
        } else {
            sessions.insert(session, at: 0)
        }
        if activeSession?.sessionId == session.sessionId {
            activeSession = session
        }
    }

    func startLogin(
        key: String,
        harness: String,
        provider: String? = nil,
        targetNode: String? = nil,
        deviceAuth: Bool = false
    ) async {
        guard let client, busyLoginKey == nil else { return }
        busyLoginKey = key
        error = nil
        defer { busyLoginKey = nil }
        do {
            let session = try await client.startHarnessLogin(
                MobileStartHarnessLoginRequest(
                    harness: harness,
                    target_node: targetNode,
                    provider: provider,
                    device_auth: deviceAuth
                )
            )
            upsert(session)
            activeSession = session
        } catch {
            self.error = error.localizedDescription
        }
    }

    func openSession(_ session: MobileBrowserHandoffSession) {
        activeSession = session
    }

    func captureFrame(sessionId: String) async throws -> MobileBrowserHandoffFrame {
        guard let client else { throw MobileBrowserHandoffError(message: "Daemon unavailable.") }
        return try await client.captureFrame(sessionId: sessionId)
    }

    func dispatchInput(sessionId: String, payload: [String: Any]) async throws -> MobileBrowserHandoffFrame {
        guard let client else { throw MobileBrowserHandoffError(message: "Daemon unavailable.") }
        let body = try JSONSerialization.data(withJSONObject: payload)
        return try await client.dispatchInput(sessionId: sessionId, jsonBody: body)
    }

    func relayCallback(sessionId: String, callbackURL: String) async throws -> String {
        guard let client else { throw MobileBrowserHandoffError(message: "Daemon unavailable.") }
        return try await client.relayOAuthCallback(sessionId: sessionId, callbackURL: callbackURL)
    }

    func verifyAuth(sessionId: String) async throws -> MobileBrowserHandoffSession {
        guard let client else { throw MobileBrowserHandoffError(message: "Daemon unavailable.") }
        let updated = try await client.verifyAuth(sessionId: sessionId)
        upsert(updated)
        if updated.isVerified {
            await refreshAll()
        }
        return updated
    }

    func completeSession(sessionId: String) async throws -> MobileBrowserHandoffSession {
        guard let client else { throw MobileBrowserHandoffError(message: "Daemon unavailable.") }
        let updated = try await client.completeSession(sessionId: sessionId, note: "Completed on iOS")
        upsert(updated)
        await refreshAll()
        return updated
    }

    func closeSession(sessionId: String) async throws -> MobileBrowserHandoffSession {
        guard let client else { throw MobileBrowserHandoffError(message: "Daemon unavailable.") }
        let updated = try await client.closeSession(sessionId: sessionId)
        upsert(updated)
        return updated
    }
}
