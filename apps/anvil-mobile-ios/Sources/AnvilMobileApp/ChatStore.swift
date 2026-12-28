import Foundation
import Observation

enum MobileAppTab: String, Hashable, Sendable {
    case chat
    case inbox
    case guidelines
    case liveIso
}

enum InboxDiscussMode: String, Hashable, Sendable {
    case direct
    case aside
}

struct InboxDiscussTurn: Identifiable, Equatable, Sendable {
    let id: String
    let isUser: Bool
    let author: String
    let text: String
    let createdAt: Date

    init(id: String = UUID().uuidString, isUser: Bool, author: String, text: String, createdAt: Date = Date()) {
        self.id = id
        self.isUser = isUser
        self.author = author
        self.text = text
        self.createdAt = createdAt
    }
}

struct InboxDiscussContext: Identifiable, Equatable, Sendable {
    let id: String
    let entryId: String
    let promptId: String?
    let projectId: String?
    let anchorKind: String
    let title: String
    let summary: String
    let cardContext: String
    let targetEntityId: String
    let targetLabel: String
    let initialMode: InboxDiscussMode
}

struct InboxToastMessage: Equatable, Sendable {
    let id: String
    let text: String
    let isError: Bool

    init(id: String = UUID().uuidString, text: String, isError: Bool = false) {
        self.id = id
        self.text = text
        self.isError = isError
    }
}

/// Pure thin bridge between Rust (`AnvilMobileClient` via UniFFI) and SwiftUI.
///
/// Holds granular `Equatable` stored properties so SwiftUI's Observation tracking only
/// re-renders subviews whose specific slice actually changed (e.g. an activity pulse never
/// invalidates the message timeline). Contains ZERO networking, JSON, or protocol logic.
@Observable
@MainActor
final class ChatStore {
    var selectedTab: MobileAppTab = .chat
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

    // Execution Inbox (Reels vertical swipe triage)
    var executionInbox: MobileExecutionInbox? = nil
    var focusedInboxEntryId: String? = nil
    var inboxAddressedCount: Int = 0
    var inboxBusyEntryId: String? = nil
    var inboxCurating: Bool = false
    var inboxToast: InboxToastMessage? = nil

    // Push notifications (Direct APNs + local fallback)
    var pushStatus: MobilePushStatus? = nil
    var showPushSettingsSheet: Bool = false
    var pushBusy: Bool = false
    var pushFeedback: String? = nil
    var pushFeedbackIsError: Bool = false

    // Direct Discuss (inter-agent Q&A keeping open Question / Inbox cards alive)
    var discussContext: InboxDiscussContext? = nil
    var discussTurnsByEntry: [String: [InboxDiscussTurn]] = [:]
    var discussBusy: Bool = false
    var discussError: String? = nil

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

    @ObservationIgnored let guidelines: GuidelinesStore
    @ObservationIgnored let globalPause = GlobalPauseStore()
    @ObservationIgnored let browserHandoff = BrowserHandoffStore()
    @ObservationIgnored let artifacts = ArtifactStore()
    @ObservationIgnored private let core: AnvilMobileClient
    @ObservationIgnored private var observerBridge: ObserverBridge?
    @ObservationIgnored private var stateEpoch: UInt64 = 0
    @ObservationIgnored private var hasAppliedSnapshot: Bool = false
    @ObservationIgnored private var lastRegisteredPushToken: String? = nil
    @ObservationIgnored private var toastDismissTask: Task<Void, Never>? = nil

    init(core: AnvilMobileClient = AnvilMobileClient(destination: nil), autoRestoreCredentials: Bool = true) {
        self.core = core
        self.guidelines = GuidelinesStore(core: core)
        let bridge = ObserverBridge { [weak self] snapshot in
            Task { @MainActor [weak self] in
                self?.apply(snapshot)
            }
        }
        self.observerBridge = bridge
        core.setObserver(observer: bridge)
        globalPause.onResult = { [weak self] message in
            self?.showInboxToast(message)
        }
        guidelines.productSpec.onCardResolved = { [weak self] message, _ in
            self?.inboxAddressedCount += 1
            self?.showInboxToast(message)
        }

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
        configurePushBridge()
    }

    var inboxTotalCount: Int {
        Int(executionInbox?.totalCount ?? 0)
    }

    var liveIsoURL: URL? {
        guard let components = URLComponents(string: serverURL),
              let host = components.host, !host.isEmpty else {
            return nil
        }
        var iso = URLComponents()
        iso.scheme = components.scheme ?? "http"
        iso.host = host
        iso.port = 4177
        iso.path = "/live"
        return iso.url
    }

    func configurePushBridge() {
        let pm = PushNotificationManager.shared
        pm.onDeviceTokenReceived = { [weak self] tokenHex, env in
            self?.registerPushTokenOnDaemon(tokenHex: tokenHex, environment: env)
        }
        pm.onDeepLinkTapped = { [weak self] link in
            self?.handlePushDeepLink(link)
        }
        if let pending = pm.consumePendingDeepLink() {
            handlePushDeepLink(pending)
        }
    }

    func handlePushDeepLink(_ link: PushDeepLink) {
        guard isPaired else { return }
        if link.surface == "chat" {
            selectedTab = .chat
            return
        }
        selectedTab = .inbox
        if let entryId = link.entryId, !entryId.isEmpty {
            focusedInboxEntryId = entryId
        }
        refreshInbox()
    }

    func openInboxReels(focusEntryId: String? = nil) {
        if let focusEntryId, !focusEntryId.isEmpty {
            focusedInboxEntryId = focusEntryId
        }
        selectedTab = .inbox
        refreshInbox()
    }

    func showInboxToast(_ text: String, isError: Bool = false) {
        toastDismissTask?.cancel()
        let toast = InboxToastMessage(text: text, isError: isError)
        inboxToast = toast
        let toastId = toast.id
        toastDismissTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(3.5))
            if self?.inboxToast?.id == toastId {
                self?.inboxToast = nil
            }
        }
    }

    func refreshInbox() {
        core.refreshInbox()
    }

    func curateInbox(force: Bool = true) {
        guard !inboxCurating else { return }
        inboxCurating = true
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let summary = try coreRef.curateInbox(force: force)
                await MainActor.run {
                    self.inboxCurating = false
                    self.showInboxToast(summary)
                }
            } catch {
                await MainActor.run {
                    self.inboxCurating = false
                    self.showInboxToast(Self.describe(error), isError: true)
                }
            }
        }
    }

    func restoreInboxCuration(entryId: String) {
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                try coreRef.restoreInboxCuration(entryId: entryId)
                await MainActor.run {
                    self.showInboxToast("Restored item to Inbox Reels.")
                }
            } catch {
                await MainActor.run {
                    self.showInboxToast(Self.describe(error), isError: true)
                }
            }
        }
    }

    func executeInboxAction(
        entryId: String,
        actionKind: String,
        payloadJson: String,
        note: String? = nil
    ) {
        guard inboxBusyEntryId == nil else { return }
        inboxBusyEntryId = entryId
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let summary = try coreRef.executeInboxAction(
                    entryId: entryId,
                    actionKind: actionKind,
                    payloadJson: payloadJson,
                    note: note
                )
                await MainActor.run {
                    self.inboxBusyEntryId = nil
                    self.inboxAddressedCount += 1
                    self.showInboxToast(summary)
                }
            } catch {
                await MainActor.run {
                    self.inboxBusyEntryId = nil
                    self.showInboxToast(Self.describe(error), isError: true)
                }
            }
        }
    }

    func snoozeInboxEntry(_ entry: MobileInboxEntry, seconds: UInt64 = 7200) {
        var dict: [String: Any] = [
            "entry_id": entry.id,
            "snooze_secs": seconds,
        ]
        if let fp = entry.fingerprint, !fp.isEmpty {
            dict["fingerprint"] = fp
        }
        let jsonData = try? JSONSerialization.data(withJSONObject: dict)
        let payloadJson = jsonData.flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
        executeInboxAction(
            entryId: entry.id,
            actionKind: "dismiss_inbox_entry",
            payloadJson: payloadJson
        )
    }

    func dismissInboxEntry(_ entry: MobileInboxEntry) {
        if let qp = entry.questionPrompt, qp.status == "pending" {
            dismissQuestion(promptID: qp.promptId, reason: "Dismissed from iOS Reels")
            inboxAddressedCount += 1
            showInboxToast("Question dismissed.")
            return
        }
        if let pr = entry.pendingReply {
            let jsonData = try? JSONSerialization.data(withJSONObject: ["message_id": pr.messageId])
            let payload = jsonData.flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
            executeInboxAction(
                entryId: entry.id,
                actionKind: "resolve_pending_reply",
                payloadJson: payload
            )
            return
        }
        var dict: [String: Any] = ["entry_id": entry.id]
        if let fp = entry.fingerprint, !fp.isEmpty {
            dict["fingerprint"] = fp
        }
        let jsonData = try? JSONSerialization.data(withJSONObject: dict)
        let payloadJson = jsonData.flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
        executeInboxAction(
            entryId: entry.id,
            actionKind: "dismiss_inbox_entry",
            payloadJson: payloadJson
        )
    }

    func answerInboxQuestion(promptID: String, answers: [MobileQuestionAnswer]) {
        answerQuestion(promptID: promptID, answers: answers)
        inboxAddressedCount += 1
        showInboxToast("Answer submitted.")
    }

    func replyToInboxPending(entry: MobileInboxEntry, replyText: String) {
        guard let pr = entry.pendingReply else { return }
        replyToPending(messageID: pr.messageId, replyText: replyText)
        inboxAddressedCount += 1
        showInboxToast("Reply sent.")
    }

    func openDiscussForInboxEntry(_ entry: MobileInboxEntry, mode: InboxDiscussMode = .direct) {
        var contextLines: [String] = []
        if !entry.summary.isEmpty {
            contextLines.append("Summary: \(entry.summary)")
        }
        if let detail = entry.detail, !detail.isEmpty {
            contextLines.append("Detail: \(detail)")
        }
        if let qp = entry.questionPrompt {
            for q in qp.questions {
                contextLines.append("Question: \(q.question)")
                for opt in q.options {
                    let desc = opt.description.map { ": \($0)" } ?? ""
                    contextLines.append("  - \(opt.label)\(desc)")
                }
            }
        }
        let anchorKind: String = {
            if entry.category == "conflicting_change" { return "conflict" }
            if entry.questionPrompt != nil || entry.category == "question_awaiting_answer" {
                return "question"
            }
            return "inbox_entry"
        }()

        let excerpt = [entry.summary, entry.detail]
            .compactMap { $0 }
            .filter { !$0.isEmpty }
            .joined(separator: "\n\n")
        prepareAsideAnchor(
            MobileChatAsideAnchor(
                kind: anchorKind,
                messageId: entry.pendingReply?.messageId,
                promptId: entry.questionPrompt?.promptId,
                entryId: entry.id,
                projectId: entry.projectId,
                title: entry.title,
                excerpt: String(excerpt.prefix(800))
            )
        )

        discussError = nil
        discussContext = InboxDiscussContext(
            id: "\(entry.id)-\(UUID().uuidString)",
            entryId: entry.id,
            promptId: entry.questionPrompt?.promptId,
            projectId: entry.projectId,
            anchorKind: anchorKind,
            title: entry.title,
            summary: entry.summary,
            cardContext: contextLines.joined(separator: "\n"),
            targetEntityId: entry.discussTargetEntityId,
            targetLabel: entry.discussTargetLabel,
            initialMode: mode
        )
    }

    func openDiscussForQuestionPrompt(
        _ prompt: MobileQuestionPrompt,
        messageId: String? = nil,
        mode: InboxDiscussMode = .direct
    ) {
        let (targetId, targetLabel) = Self.resolveDiscussTarget(for: prompt)
        var contextLines: [String] = []
        if let sum = prompt.summary, !sum.isEmpty {
            contextLines.append("Card Summary: \(sum)")
        }
        for q in prompt.questions {
            contextLines.append("Question: \(q.question)")
            for opt in q.options {
                let desc = opt.description.map { ": \($0)" } ?? ""
                contextLines.append("  - \(opt.label)\(desc)")
            }
        }
        prepareAsideAnchor(
            MobileChatAsideAnchor(
                kind: "question",
                messageId: messageId,
                promptId: prompt.promptId,
                entryId: "question:\(prompt.promptId)",
                projectId: prompt.projectId,
                title: prompt.title,
                excerpt: String((prompt.summary ?? prompt.questions.first?.question ?? "").prefix(600))
            )
        )
        discussError = nil
        discussContext = InboxDiscussContext(
            id: "question:\(prompt.promptId)-\(UUID().uuidString)",
            entryId: "question:\(prompt.promptId)",
            promptId: prompt.promptId,
            projectId: prompt.projectId,
            anchorKind: "question",
            title: prompt.title,
            summary: prompt.summary ?? prompt.questions.first?.question ?? "",
            cardContext: contextLines.joined(separator: "\n"),
            targetEntityId: targetId,
            targetLabel: targetLabel,
            initialMode: mode
        )
    }

    func sendDirectDiscussMessage(_ rawText: String, context: InboxDiscussContext) {
        let trimmed = rawText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !discussBusy else { return }

        discussBusy = true
        discussError = nil
        var history = discussTurnsByEntry[context.entryId] ?? []
        history.append(InboxDiscussTurn(isUser: true, author: "You", text: trimmed))
        discussTurnsByEntry[context.entryId] = history

        let transcript = history
            .suffix(6)
            .map { "\($0.author): \($0.text)" }
            .joined(separator: "\n")

        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let reply = try coreRef.discussInboxItem(
                    entryId: context.entryId,
                    targetEntityId: context.targetEntityId,
                    targetLabel: context.targetLabel,
                    promptId: context.promptId,
                    projectId: context.projectId,
                    cardTitle: context.title,
                    cardContext: context.cardContext,
                    transcript: transcript,
                    message: trimmed
                )
                await MainActor.run {
                    var updated = self.discussTurnsByEntry[context.entryId] ?? []
                    updated.append(
                        InboxDiscussTurn(
                            isUser: false,
                            author: reply.targetLabel,
                            text: reply.responseText
                        )
                    )
                    self.discussTurnsByEntry[context.entryId] = updated
                    self.discussBusy = false
                }
            } catch {
                await MainActor.run {
                    self.discussBusy = false
                    self.discussError = Self.describe(error)
                }
            }
        }
    }

    func registerPushTokenOnDaemon(tokenHex: String, environment: String) {
        guard isPaired, connectionPhase == .connected else { return }
        let bundleId = Bundle.main.bundleIdentifier ?? "io.hazyforge.anvilchat"
        let dedupKey = "\(serverURL)|\(tokenHex)|\(environment)"
        if lastRegisteredPushToken == dedupKey && pushStatus?.registeredOnDaemon == true {
            return
        }
        let coreRef = self.core
        Task.detached(priority: .utility) {
            do {
                let status = try coreRef.registerPushToken(
                    pushToken: tokenHex,
                    environment: environment,
                    bundleId: bundleId,
                    preferences: nil
                )
                await MainActor.run {
                    self.lastRegisteredPushToken = dedupKey
                    self.pushStatus = status
                }
            } catch {
                await MainActor.run {
                    self.pushFeedback = Self.describe(error)
                    self.pushFeedbackIsError = true
                }
            }
        }
    }

    func syncCurrentDevicePushTokenIfReady() {
        let pm = PushNotificationManager.shared
        if let token = pm.deviceTokenHex, !token.isEmpty {
            registerPushTokenOnDaemon(tokenHex: token, environment: pm.detectedEnvironment)
        } else if pm.isAuthorized {
            pm.refreshAuthorizationStatus()
        }
    }

    func updatePushPreferences(_ prefs: MobilePushPreferences) {
        pushBusy = true
        pushFeedback = nil
        pushFeedbackIsError = false
        let coreRef = self.core
        let pm = PushNotificationManager.shared
        let tokenHex = pm.deviceTokenHex
        let env = pm.detectedEnvironment
        let bundleId = Bundle.main.bundleIdentifier ?? "io.hazyforge.anvilchat"
        let alreadyRegistered = pushStatus?.registeredOnDaemon == true

        Task.detached(priority: .userInitiated) {
            do {
                let status: MobilePushStatus
                if !alreadyRegistered, let tokenHex, !tokenHex.isEmpty {
                    status = try coreRef.registerPushToken(
                        pushToken: tokenHex,
                        environment: env,
                        bundleId: bundleId,
                        preferences: prefs
                    )
                } else {
                    status = try coreRef.updatePushPreferences(preferences: prefs)
                }
                await MainActor.run {
                    self.pushStatus = status
                    self.pushBusy = false
                    self.pushFeedback = "Push preferences saved."
                    self.pushFeedbackIsError = false
                }
            } catch {
                await MainActor.run {
                    self.pushBusy = false
                    self.pushFeedback = Self.describe(error)
                    self.pushFeedbackIsError = true
                }
            }
        }
    }

    func sendTestPush() {
        pushBusy = true
        pushFeedback = nil
        pushFeedbackIsError = false
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let msg = try coreRef.sendTestPush()
                await MainActor.run {
                    self.pushBusy = false
                    self.pushFeedback = msg
                    self.pushFeedbackIsError = false
                }
            } catch {
                await MainActor.run {
                    self.pushBusy = false
                    self.pushFeedback = Self.describe(error)
                    self.pushFeedbackIsError = true
                }
            }
        }
    }

    func refreshPushStatus() {
        core.refreshPushStatus()
    }

    private func prepareAsideAnchor(_ nextAnchor: MobileChatAsideAnchor) {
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
        if asideThreads.isEmpty {
            refreshAsideThreads()
        }
    }

    private static func resolveDiscussTarget(for prompt: MobileQuestionPrompt) -> (String, String) {
        let h = (prompt.harness ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if prompt.source == "anvil_agent" {
            if h == "quota_strategist" || h == "quota-strategist" || prompt.promptId.hasPrefix("qp-qs-") {
                return ("quota_strategist", "Quota Strategist")
            }
            if h == "system_ops" || h == "system-ops" {
                return ("system_ops", "System Ops")
            }
            if h == "goal_director" || h == "goal-director" {
                return ("goal_director", "Goal Director")
            }
            if h == "efficiency_architect" || h == "efficiency-architect" || prompt.promptId.hasPrefix("qp-eff-") {
                return ("efficiency_architect", "Efficiency Architect")
            }
            if h == "inbox_steward" || h == "inbox-steward" {
                return ("inbox_steward", "Inbox Steward")
            }
        }
        if let pid = prompt.projectId, !pid.isEmpty {
            return ("project_manager:\(pid)", "\(pid) PM")
        }
        return ("system_ops", "System Ops")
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
            let urlChanged = !serverURL.isEmpty && serverURL != updated.baseURL
            serverURL = updated.baseURL
            savedEndpoints = updated.savedEndpoints
            pairingError = nil
            if urlChanged {
                guidelines.onEndpointChanged(isTabActive: selectedTab == .guidelines)
            }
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
            let urlChanged = !serverURL.isEmpty && serverURL != updated.baseURL
            serverURL = updated.baseURL
            pairingError = nil
            if urlChanged {
                guidelines.onEndpointChanged(isTabActive: selectedTab == .guidelines)
            }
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
            let urlChanged = !serverURL.isEmpty && serverURL != updated.baseURL
            serverURL = updated.baseURL
            pairingError = nil
            if urlChanged {
                guidelines.onEndpointChanged(isTabActive: selectedTab == .guidelines)
            }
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
            let urlChanged = !serverURL.isEmpty && serverURL != updated.baseURL
            serverURL = updated.baseURL
            if urlChanged {
                guidelines.onEndpointChanged(isTabActive: selectedTab == .guidelines)
            }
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
        let coreRef = self.core
        Task.detached(priority: .utility) {
            try? coreRef.unregisterPushToken()
        }
        core.clearAndDisconnect()
        KeychainStore.delete()
        PushNotificationManager.shared.resetLocalTracking()
        lastRegisteredPushToken = nil
        draftText = ""
        savedEndpoints = []
        endpointError = nil
        executionInbox = nil
        pushStatus = nil
        focusedInboxEntryId = nil
        inboxAddressedCount = 0
        inboxToast = nil
        discussContext = nil
        discussTurnsByEntry = [:]
        asideThreads = []
        activeAsideThreadId = nil
        asideError = nil
        showAsideSheet = false
        showPushSettingsSheet = false
        guidelines.reset()
        globalPause.reset()
        browserHandoff.reset()
        artifacts.reset()
        selectedTab = .chat
        isPaired = false
        pairingError = nil
    }

    private func apply(_ snapshot: MobileChatSnapshot) {
        let profileOrEpochChanged = !hasAppliedSnapshot
            || snapshot.activeProfileId != activeProfileId
            || snapshot.stateEpoch != stateEpoch
            || (snapshot.connectionPhase == .disconnected && snapshot.serverUrl.isEmpty)
        hasAppliedSnapshot = true
        let becameConnected = connectionPhase != .connected && snapshot.connectionPhase == .connected
        let lostConnection = connectionPhase == .connected && snapshot.connectionPhase != .connected
        let runtimeSwitched = snapshot.stateEpoch != stateEpoch
        stateEpoch = snapshot.stateEpoch
        if connectionPhase != snapshot.connectionPhase {
            connectionPhase = snapshot.connectionPhase
        }
        let endpointSwitched = !serverURL.isEmpty && !snapshot.serverUrl.isEmpty && serverURL != snapshot.serverUrl
        if endpointSwitched {
            guidelines.onEndpointChanged(isTabActive: selectedTab == .guidelines)
        }
        if becameConnected {
            refreshAsideThreads()
            syncCurrentDevicePushTokenIfReady()
            guidelines.onConnected(isTabActive: selectedTab == .guidelines)
            if let saved = KeychainStore.load() {
                let targetBase = snapshot.serverUrl.isEmpty ? saved.baseURL : snapshot.serverUrl
                globalPause.connect(
                    baseURL: targetBase,
                    bearerToken: saved.bearerToken
                )
                browserHandoff.connect(
                    baseURL: targetBase,
                    bearerToken: saved.bearerToken
                )
                artifacts.connect(
                    baseURL: targetBase,
                    bearerToken: saved.bearerToken
                )
            }
        } else if lostConnection {
            globalPause.disconnect()
            browserHandoff.disconnect()
            artifacts.disconnect()
        } else if runtimeSwitched && snapshot.connectionPhase == .connected {
            // Switching profile or resetting the runtime can change the pause without an event.
            Task { await globalPause.refresh() }
            Task { await browserHandoff.refreshAll() }
            Task { await artifacts.refresh() }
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
        if pushStatus != snapshot.pushStatus {
            pushStatus = snapshot.pushStatus
        }
        if executionInbox != snapshot.executionInbox {
            executionInbox = snapshot.executionInbox
            PushNotificationManager.shared.syncLocalFallbackNotifications(
                inbox: snapshot.executionInbox,
                apnsConfigured: pushStatus?.apnsConfigured ?? false,
                preferences: pushStatus?.preferences
            )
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
