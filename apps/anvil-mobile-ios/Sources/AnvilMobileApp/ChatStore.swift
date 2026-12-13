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
            self.deviceLabel = saved.deviceLabel
            try? core.connect(
                baseUrl: saved.baseURL,
                bearerToken: saved.bearerToken,
                deviceLabel: saved.deviceLabel
            )
        }
    }

    deinit {
        core.clearObserver()
    }

    func pairAndConnect(baseURL: String, code: String, deviceLabel: String) {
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
                    KeychainStore.save(
                        StoredCredentials(
                            baseURL: creds.baseUrl,
                            bearerToken: creds.bearerToken,
                            deviceID: creds.deviceId,
                            deviceLabel: creds.deviceLabel
                        )
                    )
                    self.serverURL = creds.baseUrl
                    self.deviceLabel = creds.deviceLabel
                    self.isPaired = true
                    self.isPairing = false
                    try? self.core.connect(
                        baseUrl: creds.baseUrl,
                        bearerToken: creds.bearerToken,
                        deviceLabel: creds.deviceLabel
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

    func connectWithToken(baseURL: String, bearerToken: String, deviceLabel: String) {
        let trimmedURL = baseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedTok = bearerToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? "iPhone"
            : deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines)

        pairingError = nil
        do {
            try core.connect(baseUrl: trimmedURL, bearerToken: trimmedTok, deviceLabel: label)
            KeychainStore.save(
                StoredCredentials(
                    baseURL: trimmedURL,
                    bearerToken: trimmedTok,
                    deviceID: "manual-token",
                    deviceLabel: label
                )
            )
            self.serverURL = trimmedURL
            self.deviceLabel = label
            self.isPaired = true
        } catch {
            self.pairingError = Self.describe(error)
        }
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

        if connectionPhase != snapshot.connectionPhase {
            connectionPhase = snapshot.connectionPhase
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
