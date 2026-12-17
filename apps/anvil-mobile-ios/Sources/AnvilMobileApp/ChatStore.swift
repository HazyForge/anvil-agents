import Foundation
import Observation

/// Pure thin bridge between Rust (`AnvilMobileClient` via UniFFI) and SwiftUI.
///
/// Holds granular `Equatable` stored properties so SwiftUI's Observation tracking only
/// re-renders subviews whose specific slice actually changed (e.g. an activity pulse never
/// invalidates the message timeline). Contains ZERO networking, JSON, or protocol logic.
@Observable
@MainActor
final class ChatStore {
    var isPaired: Bool = false
    var isPairing: Bool = false
    var pairingError: String? = nil

    var serverURL: String = ""
    var savedEndpoints: [SavedEndpoint] = []
    var endpointError: String? = nil
    var deviceLabel: String = "iPhone"
    var activeProfileId: String = "main"
    var activeProfileName: String = "Main"
    var draftText: String = ""
    var connectionPhase: MobileConnectionPhase = .disconnected
    var cluster: MobileClusterSummary? = nil
    var availableWorkers: [MobileWorkerHost] = []
    var selectedWorker: String? = nil
    var activity: MobileChatActivity = .idle
    var syncProgress: MobileSyncProgress? = nil
    var messages: [MobileChatMessage] = []
    var pendingReplies: [MobilePendingReply] = []
    var hasMoreHistory: Bool = false
    var isLoadingHistory: Bool = false
    var lastError: String? = nil

    // In-chat Aside Advisor (omniscient read-only side thread persisted in daemon.db)
    var asideThreads: [MobileChatAsideThread] = []
    var activeAsideThreadId: String? = nil
    var asideAnchor: MobileChatAsideAnchor = MobileChatAsideAnchor(
        kind: "chat",
        messageId: nil,
        promptId: nil,
        entryId: nil,
        projectId: nil,
        title: nil,
        excerpt: nil
    )
    var asideBusy: Bool = false
    var asideError: String? = nil
    var showAsideSheet: Bool = false

    @ObservationIgnored private let core: AnvilMobileClient
    @ObservationIgnored private var observerBridge: ObserverBridge?
    @ObservationIgnored private var stateEpoch: UInt64 = 0
    @ObservationIgnored private var hasAppliedSnapshot: Bool = false

    init(core: AnvilMobileClient = AnvilMobileClient(destination: nil), autoRestoreCredentials: Bool = true) {
        self.core = core
        let bridge = ObserverBridge { [weak self] snapshot in
            Task { @MainActor [weak self] in
                self?.apply(snapshot)
            }
        }
        self.observerBridge = bridge
        core.setObserver(observer: bridge)

        if autoRestoreCredentials, let saved = KeychainStore.load() {
            self.isPaired = true
            self.serverURL = saved.baseURL
            self.savedEndpoints = saved.savedEndpoints
            self.deviceLabel = saved.deviceLabel
            try? core.connect(
                baseUrl: saved.baseURL,
                bearerToken: saved.bearerToken,
                deviceLabel: saved.deviceLabel
            )
        }
    }

    var activeEndpoint: SavedEndpoint? {
        let normActive = SavedEndpoint.normalizedURL(serverURL).lowercased()
        return savedEndpoints.first {
            SavedEndpoint.normalizedURL($0.url).lowercased() == normActive
        }
    }

    var alternateEndpoint: SavedEndpoint? {
        guard savedEndpoints.count >= 2 else { return nil }
        let normActive = SavedEndpoint.normalizedURL(serverURL).lowercased()
        if let idx = savedEndpoints.firstIndex(where: {
            SavedEndpoint.normalizedURL($0.url).lowercased() == normActive
        }) {
            return savedEndpoints[(idx + 1) % savedEndpoints.count]
        }
        return savedEndpoints.first
    }

    deinit {
        core.clearObserver()
    }

    func pairAndConnect(
        baseURL: String,
        code: String,
        deviceLabel: String,
        initialEndpoints: [SavedEndpoint] = []
    ) {
        isPairing = true
        pairingError = nil
        let coreRef = self.core

        Task.detached(priority: .userInitiated) {
            do {
                let creds = try coreRef.pairWithCode(
                    baseUrl: baseURL,
                    code: code,
                    deviceLabel: deviceLabel
                )
                await MainActor.run {
                    let stored = StoredCredentials(
                        baseURL: creds.baseUrl,
                        bearerToken: creds.bearerToken,
                        deviceID: creds.deviceId,
                        deviceLabel: creds.deviceLabel,
                        savedEndpoints: initialEndpoints
                    )
                    KeychainStore.save(stored)
                    self.serverURL = stored.baseURL
                    self.savedEndpoints = stored.savedEndpoints
                    self.deviceLabel = stored.deviceLabel
                    self.endpointError = nil
                    self.isPaired = true
                    self.isPairing = false
                    try? self.core.connect(
                        baseUrl: stored.baseURL,
                        bearerToken: stored.bearerToken,
                        deviceLabel: stored.deviceLabel
                    )
                }
            } catch {
                await MainActor.run {
                    self.isPairing = false
                    self.pairingError = Self.describe(error)
                }
            }
        }
    }

    func connectWithToken(
        baseURL: String,
        bearerToken: String,
        deviceLabel: String,
        initialEndpoints: [SavedEndpoint] = []
    ) {
        let trimmedURL = SavedEndpoint.normalizedURL(baseURL)
        let trimmedTok = bearerToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? "iPhone"
            : deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines)

        pairingError = nil
        do {
            try core.connect(baseUrl: trimmedURL, bearerToken: trimmedTok, deviceLabel: label)
            let stored = StoredCredentials(
                baseURL: trimmedURL,
                bearerToken: trimmedTok,
                deviceID: "manual-token",
                deviceLabel: label,
                savedEndpoints: initialEndpoints
            )
            KeychainStore.save(stored)
            self.serverURL = stored.baseURL
            self.savedEndpoints = stored.savedEndpoints
            self.deviceLabel = stored.deviceLabel
            self.endpointError = nil
            self.isPaired = true
        } catch {
            self.pairingError = Self.describe(error)
        }
    }

    /// Switch the active daemon endpoint while preserving the paired device bearer token in Keychain.
    @discardableResult
    func switchEndpoint(to rawURL: String) -> Bool {
        let normalized = SavedEndpoint.normalizedURL(rawURL)
        guard !normalized.isEmpty else {
            endpointError = "Enter a valid daemon URL (e.g. http://host:4180)."
            return false
        }
        guard let saved = KeychainStore.load() else {
            endpointError = "No paired device credentials found."
            return false
        }
        endpointError = nil
        do {
            try core.connect(
                baseUrl: normalized,
                bearerToken: saved.bearerToken,
                deviceLabel: saved.deviceLabel
            )
            let updated = StoredCredentials(
                baseURL: normalized,
                bearerToken: saved.bearerToken,
                deviceID: saved.deviceID,
                deviceLabel: saved.deviceLabel,
                savedEndpoints: savedEndpoints
            )
            KeychainStore.save(updated)
            serverURL = updated.baseURL
            savedEndpoints = updated.savedEndpoints
            pairingError = nil
            return true
        } catch {
            endpointError = Self.describe(error)
            return false
        }
    }

    /// Add or update a saved endpoint by normalized URL, optionally switching to it immediately.
    @discardableResult
    func saveEndpoint(label: String, url rawURL: String, connectImmediately: Bool = true) -> Bool {
        let normalized = SavedEndpoint.normalizedURL(rawURL)
        guard !normalized.isEmpty,
              let components = URLComponents(string: normalized),
              let scheme = components.scheme?.lowercased(),
              (scheme == "http" || scheme == "https"),
              let host = components.host, !host.isEmpty else {
            endpointError = "Enter a valid http:// or https:// daemon URL."
            return false
        }
        guard let saved = KeychainStore.load() else {
            endpointError = "No paired device credentials found."
            return false
        }

        let trimmedLabel = label.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedLabel = trimmedLabel.isEmpty ? SavedEndpoint.defaultLabel(for: normalized) : trimmedLabel
        var next = savedEndpoints
        if let idx = next.firstIndex(where: {
            SavedEndpoint.normalizedURL($0.url).lowercased() == normalized.lowercased()
        }) {
            next[idx].label = resolvedLabel
            next[idx].url = normalized
        } else {
            next.append(SavedEndpoint(label: resolvedLabel, url: normalized))
        }

        endpointError = nil
        if connectImmediately {
            do {
                try core.connect(
                    baseUrl: normalized,
                    bearerToken: saved.bearerToken,
                    deviceLabel: saved.deviceLabel
                )
            } catch {
                endpointError = Self.describe(error)
                return false
            }
        }

        let targetBase = connectImmediately ? normalized : saved.baseURL
        let updated = StoredCredentials(
            baseURL: targetBase,
            bearerToken: saved.bearerToken,
            deviceID: saved.deviceID,
            deviceLabel: saved.deviceLabel,
            savedEndpoints: next
        )
        KeychainStore.save(updated)
        savedEndpoints = updated.savedEndpoints
        if connectImmediately {
            serverURL = updated.baseURL
            pairingError = nil
        }
        return true
    }

    /// Rename or update an existing saved endpoint in place; reconnects if it is currently active.
    @discardableResult
    func updateEndpoint(id: String, label: String, url rawURL: String) -> Bool {
        let normalized = SavedEndpoint.normalizedURL(rawURL)
        guard !normalized.isEmpty,
              let components = URLComponents(string: normalized),
              let scheme = components.scheme?.lowercased(),
              (scheme == "http" || scheme == "https"),
              let host = components.host, !host.isEmpty else {
            endpointError = "Enter a valid http:// or https:// daemon URL."
            return false
        }
        guard let saved = KeychainStore.load(),
              let idx = savedEndpoints.firstIndex(where: { $0.id == id }) else {
            return false
        }

        let wasActive = SavedEndpoint.normalizedURL(savedEndpoints[idx].url).lowercased()
            == SavedEndpoint.normalizedURL(serverURL).lowercased()
        let trimmedLabel = label.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedLabel = trimmedLabel.isEmpty ? SavedEndpoint.defaultLabel(for: normalized) : trimmedLabel

        var next = savedEndpoints
        next[idx].label = resolvedLabel
        next[idx].url = normalized

        endpointError = nil
        if wasActive {
            do {
                try core.connect(
                    baseUrl: normalized,
                    bearerToken: saved.bearerToken,
                    deviceLabel: saved.deviceLabel
                )
            } catch {
                endpointError = Self.describe(error)
                return false
            }
        }

        let updated = StoredCredentials(
            baseURL: wasActive ? normalized : saved.baseURL,
            bearerToken: saved.bearerToken,
            deviceID: saved.deviceID,
            deviceLabel: saved.deviceLabel,
            savedEndpoints: next
        )
        KeychainStore.save(updated)
        savedEndpoints = updated.savedEndpoints
        if wasActive {
            serverURL = updated.baseURL
            pairingError = nil
        }
        return true
    }

    func removeEndpoint(id: String) {
        guard savedEndpoints.count > 1,
              let saved = KeychainStore.load(),
              let idx = savedEndpoints.firstIndex(where: { $0.id == id }) else {
            return
        }
        let removingActive = SavedEndpoint.normalizedURL(savedEndpoints[idx].url).lowercased()
            == SavedEndpoint.normalizedURL(serverURL).lowercased()
        var next = savedEndpoints
        next.remove(at: idx)
        guard let fallback = next.first else { return }

        let targetBase = removingActive ? fallback.url : saved.baseURL
        if removingActive {
            try? core.connect(
                baseUrl: targetBase,
                bearerToken: saved.bearerToken,
                deviceLabel: saved.deviceLabel
            )
        }
        let updated = StoredCredentials(
            baseURL: targetBase,
            bearerToken: saved.bearerToken,
            deviceID: saved.deviceID,
            deviceLabel: saved.deviceLabel,
            savedEndpoints: next
        )
        KeychainStore.save(updated)
        savedEndpoints = updated.savedEndpoints
        if removingActive {
            serverURL = updated.baseURL
        }
    }

    func toggleToNextEndpoint() {
        guard let next = alternateEndpoint else { return }
        switchEndpoint(to: next.url)
    }

    func selectWorker(_ label: String?) {
        core.setTargetWorker(workerLabel: label)
    }

    func setDraft(_ text: String) {
        draftText = text
        core.setDraft(text: text)
    }

    func sendMessage(_ content: String) {
        core.sendMessage(content: content)
    }

    func retryFailedMessage(localID: String) {
        core.retryFailedMessage(localId: localID)
    }

    func replyToPending(messageID: String, replyText: String) {
        core.replyToPending(pendingMessageId: messageID, replyText: replyText)
    }

    func answerQuestion(promptID: String, answers: [MobileQuestionAnswer]) {
        core.answerQuestion(promptId: promptID, answers: answers)
    }

    func dismissQuestion(promptID: String, reason: String? = nil) {
        core.dismissQuestion(promptId: promptID, reason: reason)
    }

    var activeAsideThread: MobileChatAsideThread? {
        guard let activeAsideThreadId else { return nil }
        return asideThreads.first { $0.threadId == activeAsideThreadId }
    }

    func refreshAsideThreads() {
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            if let threads = try? coreRef.listChatAsides(limit: 40) {
                await MainActor.run {
                    self.asideThreads = threads
                    if let activeId = self.activeAsideThreadId,
                       !threads.contains(where: { $0.threadId == activeId }) {
                        self.activeAsideThreadId = threads.first?.threadId
                    }
                }
            }
        }
    }

    func openAside(anchor: MobileChatAsideAnchor? = nil) {
        let nextAnchor = anchor ?? MobileChatAsideAnchor(
            kind: "chat",
            messageId: nil,
            promptId: nil,
            entryId: nil,
            projectId: nil,
            title: nil,
            excerpt: nil
        )
        asideAnchor = nextAnchor
        asideError = nil

        if let matched = asideThreads.first(where: { thread in
            if let pid = nextAnchor.promptId, !pid.isEmpty, thread.anchor.promptId == pid {
                return true
            }
            if let eid = nextAnchor.entryId, !eid.isEmpty, thread.anchor.entryId == eid {
                return true
            }
            if let mid = nextAnchor.messageId, !mid.isEmpty, thread.anchor.messageId == mid {
                return true
            }
            return false
        }) {
            activeAsideThreadId = matched.threadId
        } else if nextAnchor.kind != "chat" {
            activeAsideThreadId = nil
        } else if activeAsideThreadId == nil, let first = asideThreads.first {
            activeAsideThreadId = first.threadId
        }

        showAsideSheet = true
        if asideThreads.isEmpty {
            refreshAsideThreads()
        }
    }

    func startNewAsideThread() {
        activeAsideThreadId = nil
        asideAnchor = MobileChatAsideAnchor(
            kind: "chat",
            messageId: nil,
            promptId: nil,
            entryId: nil,
            projectId: nil,
            title: nil,
            excerpt: nil
        )
        asideError = nil
    }

    func selectAsideThread(_ threadId: String?) {
        activeAsideThreadId = threadId
        asideError = nil
        if let threadId, let matched = asideThreads.first(where: { $0.threadId == threadId }) {
            asideAnchor = matched.anchor
        }
    }

    func sendAsideMessage(_ rawText: String) {
        let trimmed = rawText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !asideBusy else { return }
        asideBusy = true
        asideError = nil
        let coreRef = self.core
        let threadId = self.activeAsideThreadId
        let anchor = self.asideAnchor

        Task.detached(priority: .userInitiated) {
            do {
                let updated = try coreRef.sendChatAside(
                    threadId: threadId,
                    anchor: anchor,
                    message: trimmed
                )
                await MainActor.run {
                    var next = self.asideThreads.filter { $0.threadId != updated.threadId }
                    next.insert(updated, at: 0)
                    self.asideThreads = next
                    self.activeAsideThreadId = updated.threadId
                    self.asideAnchor = updated.anchor
                    self.asideBusy = false
                }
            } catch {
                await MainActor.run {
                    self.asideBusy = false
                    self.asideError = Self.describe(error)
                }
            }
        }
    }

    func clearActiveAsideThread() {
        guard let threadId = activeAsideThreadId, !asideBusy else { return }
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            _ = try? coreRef.clearChatAside(threadId: threadId)
            await MainActor.run {
                self.asideThreads.removeAll { $0.threadId == threadId }
                self.activeAsideThreadId = self.asideThreads.first?.threadId
                if let next = self.activeAsideThread {
                    self.asideAnchor = next.anchor
                } else {
                    self.asideAnchor = MobileChatAsideAnchor(
                        kind: "chat",
                        messageId: nil,
                        promptId: nil,
                        entryId: nil,
                        projectId: nil,
                        title: nil,
                        excerpt: nil
                    )
                }
            }
        }
    }

    func useAsideReplyInMainChat(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if draftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            setDraft(trimmed)
        } else {
            setDraft(draftText + "\n\n" + trimmed)
        }
        showAsideSheet = false
    }

    func loadOlderMessages() {
        core.loadOlderMessages()
    }

    func reconnect() {
        guard let saved = KeychainStore.load() else { return }
        try? core.connect(
            baseUrl: saved.baseURL,
            bearerToken: saved.bearerToken,
            deviceLabel: saved.deviceLabel
        )
    }

    func refreshStatus() {
        core.refreshStatus()
    }

    func unpair() {
        core.clearAndDisconnect()
        KeychainStore.delete()
        draftText = ""
        savedEndpoints = []
        endpointError = nil
        asideThreads = []
        activeAsideThreadId = nil
        asideError = nil
        showAsideSheet = false
        isPaired = false
        pairingError = nil
    }

    private func apply(_ snapshot: MobileChatSnapshot) {
        let profileOrEpochChanged = !hasAppliedSnapshot
            || snapshot.activeProfileId != activeProfileId
            || snapshot.stateEpoch != stateEpoch
            || (snapshot.connectionPhase == .disconnected && snapshot.serverUrl.isEmpty)
        hasAppliedSnapshot = true
        stateEpoch = snapshot.stateEpoch

        let becameConnected = connectionPhase != .connected && snapshot.connectionPhase == .connected
        if connectionPhase != snapshot.connectionPhase {
            connectionPhase = snapshot.connectionPhase
        }
        if becameConnected {
            refreshAsideThreads()
        }
        if activeProfileId != snapshot.activeProfileId {
            activeProfileId = snapshot.activeProfileId
        }
        if activeProfileName != snapshot.activeProfileName {
            activeProfileName = snapshot.activeProfileName
        }
        if profileOrEpochChanged && draftText != snapshot.draftText {
            draftText = snapshot.draftText
        }
        if !snapshot.serverUrl.isEmpty && serverURL != snapshot.serverUrl {
            serverURL = snapshot.serverUrl
        }
        if let label = snapshot.deviceLabel, !label.isEmpty, deviceLabel != label {
            deviceLabel = label
        }
        if cluster != snapshot.cluster {
            cluster = snapshot.cluster
        }
        if availableWorkers != snapshot.availableWorkers {
            availableWorkers = snapshot.availableWorkers
        }
        if selectedWorker != snapshot.selectedWorker {
            selectedWorker = snapshot.selectedWorker
        }
        if activity != snapshot.activity {
            activity = snapshot.activity
        }
        if syncProgress != snapshot.syncProgress {
            syncProgress = snapshot.syncProgress
        }
        if messages != snapshot.messages {
            messages = snapshot.messages
        }
        if pendingReplies != snapshot.pendingReplies {
            pendingReplies = snapshot.pendingReplies
        }
        if hasMoreHistory != snapshot.hasMoreHistory {
            hasMoreHistory = snapshot.hasMoreHistory
        }
        if isLoadingHistory != snapshot.isLoadingHistory {
            isLoadingHistory = snapshot.isLoadingHistory
        }
        if lastError != snapshot.lastError {
            lastError = snapshot.lastError
        }

        if snapshot.connectionPhase == .authFailed {
            let nextError = snapshot.lastError ?? "Device token was rejected or revoked. Please pair again."
            if pairingError != nextError {
                pairingError = nextError
            }
        }
    }

    private static func describe(_ error: Error) -> String {
        if let err = error as? MobileClientError {
            switch err {
            case .InvalidInput(let message),
                 .Unauthorized(let message),
                 .Network(let message),
                 .Protocol(let message):
                return message
            }
        }
        return error.localizedDescription
    }
}

private final class ObserverBridge: MobileChatObserver, @unchecked Sendable {
    private let handler: @Sendable (MobileChatSnapshot) -> Void

    init(_ handler: @escaping @Sendable (MobileChatSnapshot) -> Void) {
        self.handler = handler
    }

    func onStateChanged(snapshot: MobileChatSnapshot) {
        handler(snapshot)
    }
}
