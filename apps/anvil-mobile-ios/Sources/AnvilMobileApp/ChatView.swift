import SwiftUI

struct ChatView: View {
    let store: ChatStore

    @State private var showInfoSheet = false
    @State private var openAddEndpointOnSheet = false
    @State private var showPendingRepliesSheet = false
    @FocusState private var composerFocused: Bool

    private let bottomAnchorID = "chat-bottom-anchor"

    private var liveIsoURL: URL? {
        store.liveIsoURL
    }

    private var visiblePendingReplies: [MobilePendingReply] {
        let inlineOpenPromptIDs = Set(
            store.messages.flatMap { msg in
                msg.questionPrompts
                    .filter { $0.status == "pending" }
                    .map(\.promptId)
            }
        )
        return store.pendingReplies.filter { item in
            guard let qp = item.questionPrompt else { return true }
            return !inlineOpenPromptIDs.contains(qp.promptId)
        }
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if !composerFocused {
                    ChatNoticesRibbonView(
                        inboxTotalCount: store.inboxTotalCount,
                        pendingReplies: visiblePendingReplies,
                        browserHandoff: store.connectionPhase == .connected ? store.browserHandoff : nil,
                        onOpenInbox: {
                            composerFocused = false
                            store.openInboxReels()
                        },
                        onOpenPending: {
                            composerFocused = false
                            showPendingRepliesSheet = true
                        }
                    )
                    .transition(.move(edge: .top).combined(with: .opacity))
                }

                if let sync = store.syncProgress, sync.isSyncing {
                    SyncProgressBannerView(progress: sync)
                }

                if store.connectionPhase == .authFailed {
                    AuthErrorBanner(
                        message: store.lastError ?? "Device token revoked.",
                        onRepair: { store.unpair() }
                    )
                } else if store.connectionPhase != .connected {
                    EndpointSwitchBanner(
                        phase: store.connectionPhase,
                        activeLabel: store.activeEndpoint?.label
                            ?? SavedEndpoint.defaultLabel(for: store.serverURL),
                        alternateEndpoint: store.alternateEndpoint,
                        onSwitchAlternate: {
                            store.toggleToNextEndpoint()
                        },
                        onManageEndpoints: {
                            openAddEndpointOnSheet = store.savedEndpoints.count <= 1
                            showInfoSheet = true
                        }
                    )
                }

                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(spacing: 10) {
                            if store.hasMoreHistory {
                                LoadOlderButton(
                                    isLoading: store.isLoadingHistory,
                                    onTap: { store.loadOlderMessages() }
                                )
                            }

                            if store.messages.isEmpty {
                                EmptyTimelinePlaceholder(phase: store.connectionPhase)
                            } else {
                                ForEach(store.messages, id: \.id) { message in
                                    MessageBubbleRow(
                                        message: message,
                                        artifactStore: store.artifacts,
                                        onRetry: { store.retryFailedMessage(localID: message.id) },
                                        onAnswerQuestion: { promptID, answers in
                                            store.answerQuestion(promptID: promptID, answers: answers)
                                        },
                                        onDismissQuestion: { promptID, reason in
                                            store.dismissQuestion(promptID: promptID, reason: reason)
                                        },
                                        onDiscussMessage: {
                                            store.openAside(
                                                anchor: MobileChatAsideAnchor(
                                                    kind: "message",
                                                    messageId: message.id,
                                                    promptId: nil,
                                                    entryId: nil,
                                                    projectId: message.projectId,
                                                    title: message.senderKind == .user ? "Your message" : "Anvil reply",
                                                    excerpt: String(message.content.prefix(320))
                                                )
                                            )
                                        },
                                        onDiscussQuestionDirect: { prompt in
                                            store.openDiscussForQuestionPrompt(
                                                prompt,
                                                messageId: message.id,
                                                mode: .direct
                                            )
                                        },
                                        onDiscussQuestionAside: { prompt in
                                            store.openDiscussForQuestionPrompt(
                                                prompt,
                                                messageId: message.id,
                                                mode: .aside
                                            )
                                        }
                                    )
                                    .id(message.id)
                                }
                            }

                            Color.clear
                                .frame(height: 1)
                                .id(bottomAnchorID)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                    }
                    .scrollDismissesKeyboard(.interactively)
                    .onChange(of: store.messages.last?.id) { _, _ in
                        withAnimation(.easeOut(duration: 0.2)) {
                            proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                        }
                    }
                    .onAppear {
                        proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                    }
                }

                ActivityPillView(activity: store.activity)

                if !store.availableWorkers.isEmpty {
                    WorkerTargetBarView(
                        workers: store.availableWorkers,
                        selectedWorker: store.selectedWorker,
                        onSelect: { label in
                            store.selectWorker(label)
                        }
                    )
                }

                ComposerBarView(
                    text: Binding(
                        get: { store.draftText },
                        set: { store.setDraft($0) }
                    ),
                    isFocused: $composerFocused,
                    onSend: {
                        let outgoing = store.draftText
                        store.setDraft("")
                        store.sendMessage(outgoing)
                    }
                )
            }
            .background(Color(red: 0.04, green: 0.055, blue: 0.08))
            .animation(.snappy(duration: 0.2), value: composerFocused)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        composerFocused = false
                        store.showPushSettingsSheet = true
                    } label: {
                        let active = PushNotificationManager.shared.isAuthorized
                            && (store.pushStatus?.preferences.enabled ?? true)
                        Image(systemName: active ? "bell.badge.fill" : "bell.slash")
                            .font(.subheadline.weight(.semibold))
                    }
                    .tint(PushNotificationManager.shared.isAuthorized ? Color.orange : Color.secondary)
                    .accessibilityLabel("Push notification settings")
                }
                ToolbarItem(placement: .principal) {
                    Menu {
                        if !store.savedEndpoints.isEmpty {
                            Section("Daemon Endpoints") {
                                ForEach(store.savedEndpoints) { endpoint in
                                    let isCurrent = SavedEndpoint.normalizedURL(endpoint.url).lowercased()
                                        == SavedEndpoint.normalizedURL(store.serverURL).lowercased()
                                    Button {
                                        if !isCurrent {
                                            store.switchEndpoint(to: endpoint.url)
                                        }
                                    } label: {
                                        if isCurrent {
                                            Label(endpoint.label, systemImage: "checkmark")
                                        } else {
                                            Text(endpoint.label)
                                        }
                                    }
                                }
                            }
                        }

                        Divider()

                        Button {
                            openAddEndpointOnSheet = false
                            store.refreshStatus()
                            showInfoSheet = true
                        } label: {
                            Label("Manage Endpoints…", systemImage: "slider.horizontal.3")
                        }

                        Button {
                            store.reconnect()
                        } label: {
                            Label("Reconnect & Sync", systemImage: "arrow.clockwise")
                        }

                        Divider()

                        Button {
                            store.browserHandoff.showAuthSheet = true
                        } label: {
                            Label("Harness Sign-In…", systemImage: "person.badge.key")
                        }

                        GlobalPauseMenuButton(store: store.globalPause)
                    } label: {
                        TopologyHeaderView(
                            phase: store.connectionPhase,
                            cluster: store.cluster,
                            activeProfileName: store.activeProfileName,
                            endpointLabel: store.savedEndpoints.count >= 2 ? store.activeEndpoint?.label : nil
                        )
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Switch daemon endpoint or view connection status")
                }
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button {
                        composerFocused = false
                        store.artifacts.showBrowserSheet = true
                    } label: {
                        HStack(spacing: 3) {
                            Image(systemName: "film.stack")
                            if store.artifacts.unreadCount > 0 {
                                Text("\(store.artifacts.unreadCount)")
                                    .font(.caption2.weight(.bold))
                            }
                        }
                    }
                    .tint(store.artifacts.unreadCount > 0 ? .orange : .secondary)
                    .accessibilityLabel("Browse project artifacts and videos")

                    Button {
                        composerFocused = false
                        store.openAside(anchor: nil)
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "bubble.left.and.text.bubble.right")
                            if !store.asideThreads.isEmpty {
                                Text("\(store.asideThreads.count)")
                                    .font(.caption2.weight(.bold))
                            }
                        }
                    }
                    .tint(.cyan)
                    .accessibilityLabel("Open read-only Chat Aside advisor")

                    Button {
                        openAddEndpointOnSheet = false
                        store.refreshStatus()
                        showInfoSheet = true
                    } label: {
                        Image(systemName: "info.circle")
                    }
                    .accessibilityLabel("Daemon and cluster details")
                }
            }
            .navigationBarTitleDisplayMode(.inline)
            .sheet(isPresented: $showPendingRepliesSheet) {
                PendingRepliesSheetView(
                    items: visiblePendingReplies,
                    onChoose: { messageID, choice in
                        store.replyToPending(messageID: messageID, replyText: choice)
                    },
                    onAnswerQuestion: { promptID, answers in
                        store.answerQuestion(promptID: promptID, answers: answers)
                    },
                    onDismissQuestion: { promptID, reason in
                        store.dismissQuestion(promptID: promptID, reason: reason)
                    },
                    onDiscussQuestionDirect: { prompt, messageID in
                        showPendingRepliesSheet = false
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(320))
                            store.openDiscussForQuestionPrompt(
                                prompt,
                                messageId: messageID,
                                mode: .direct
                            )
                        }
                    },
                    onDiscussQuestionAside: { prompt, messageID in
                        showPendingRepliesSheet = false
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(320))
                            store.openDiscussForQuestionPrompt(
                                prompt,
                                messageId: messageID,
                                mode: .aside
                            )
                        }
                    },
                    onDiscussAside: { item in
                        showPendingRepliesSheet = false
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(320))
                            store.openAside(
                                anchor: MobileChatAsideAnchor(
                                    kind: item.questionPrompt != nil ? "question" : "message",
                                    messageId: item.messageId,
                                    promptId: item.questionPrompt?.promptId,
                                    entryId: nil,
                                    projectId: item.projectId,
                                    title: item.title ?? item.kind.capitalized,
                                    excerpt: String((item.question ?? item.content).prefix(320))
                                )
                            )
                        }
                    },
                    onOpenInboxReels: {
                        showPendingRepliesSheet = false
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(250))
                            store.openInboxReels()
                        }
                    }
                )
                .environment(store.guidelines.productSpec)
                .presentationDetents([.medium, .large])
                .presentationDragIndicator(.visible)
            }
            .sheet(
                isPresented: Binding(
                    get: { store.showAsideSheet },
                    set: { store.showAsideSheet = $0 }
                )
            ) {
                ChatAsideSheetView(store: store)
            }
            .sheet(isPresented: $showInfoSheet) {
                DaemonInfoSheet(
                    store: store,
                    liveIsoURL: liveIsoURL?.absoluteString ?? "-",
                    startAddingEndpoint: openAddEndpointOnSheet,
                    onReconnect: {
                        store.reconnect()
                    },
                    onUnpair: {
                        showInfoSheet = false
                        store.unpair()
                    }
                )
            }
        }
    }
}

private struct TopologyHeaderView: View {
    let phase: MobileConnectionPhase
    let cluster: MobileClusterSummary?
    let activeProfileName: String
    let endpointLabel: String?

    var body: some View {
        VStack(spacing: 1) {
            HStack(spacing: 5) {
                Circle()
                    .fill(dotColor)
                    .frame(width: 8, height: 8)
                    .accessibilityHidden(true)
                Text("Anvil Agents")
                    .font(.headline)
                    .foregroundStyle(.primary)
                Image(systemName: "chevron.down")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
            }
            Text(subtitle)
                .font(.caption2)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Anvil Agents, \(subtitle)")
    }

    private var dotColor: Color {
        switch phase {
        case .connected: return .green
        case .connecting, .reconnecting: return .orange
        case .disconnected, .authFailed: return .red
        }
    }

    private var subtitle: String {
        let prefix: String
        switch phase {
        case .connected: prefix = ""
        case .connecting: prefix = "Connecting · "
        case .reconnecting: prefix = "Reconnecting · "
        case .disconnected: prefix = "Offline · "
        case .authFailed: prefix = "Auth Failed · "
        }
        let base: String
        if let c = cluster {
            if c.role == "follower", let leader = c.leaderLabel, !leader.isEmpty {
                base = "\(prefix)\(c.nodeLabel) (follower) → \(leader)"
            } else {
                base = "\(prefix)\(c.nodeLabel) (\(c.role))"
            }
        } else if let ep = endpointLabel, !ep.isEmpty {
            base = "\(prefix)\(ep)"
        } else {
            base = prefix.isEmpty ? "Connected" : String(prefix.dropLast(3))
        }
        let trimmedProfile = activeProfileName.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmedProfile.isEmpty && trimmedProfile.lowercased() != "main" {
            return "\(base) · \(trimmedProfile)"
        }
        return base
    }
}

private struct EndpointSwitchBanner: View {
    let phase: MobileConnectionPhase
    let activeLabel: String
    let alternateEndpoint: SavedEndpoint?
    let onSwitchAlternate: () -> Void
    let onManageEndpoints: () -> Void

    private var statusText: String {
        switch phase {
        case .connecting: return "Connecting to \(activeLabel)…"
        case .reconnecting: return "Reconnecting to \(activeLabel)…"
        case .disconnected: return "Offline on \(activeLabel)"
        case .connected, .authFailed: return activeLabel
        }
    }

    var body: some View {
        HStack(spacing: 10) {
            if phase == .connecting || phase == .reconnecting {
                ProgressView()
                    .controlSize(.mini)
                    .tint(.cyan)
            } else {
                Image(systemName: "wifi.exclamationmark")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityHidden(true)
            }

            Text(statusText)
                .font(.caption)
                .foregroundStyle(.primary)
                .lineLimit(1)

            Spacer(minLength: 6)

            if let alt = alternateEndpoint {
                Button {
                    onSwitchAlternate()
                } label: {
                    Label("Switch to \(alt.label)", systemImage: "arrow.triangle.2.circlepath")
                        .font(.caption2.weight(.semibold))
                }
                .buttonStyle(.borderedProminent)
                .tint(.cyan)
                .controlSize(.mini)
            } else {
                Button("Switch Endpoint…", action: onManageEndpoints)
                    .font(.caption2.weight(.semibold))
                    .buttonStyle(.borderedProminent)
                    .tint(.cyan)
                    .controlSize(.mini)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(Color.cyan.opacity(0.11))
    }
}

private struct SyncProgressBannerView: View {
    let progress: MobileSyncProgress

    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.mini)
                .tint(.cyan)
            Text(labelText)
                .font(.caption)
                .foregroundStyle(.cyan)
                .lineLimit(1)
            Spacer()
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 6)
        .background(Color.cyan.opacity(0.1))
    }

    private var labelText: String {
        let total = progress.totalToReplay > 0 ? "\(progress.totalToReplay)" : "?"
        return "Syncing events (\(progress.replayedCount)/\(total))…"
    }
}

/// Unified single-row notice pill bar keeping Chat uncluttered (auto-hidden while typing).
private struct ChatNoticesRibbonView: View {
    let inboxTotalCount: Int
    let pendingReplies: [MobilePendingReply]
    let browserHandoff: BrowserHandoffStore?
    let onOpenInbox: () -> Void
    let onOpenPending: () -> Void

    private var waitingSessions: [MobileBrowserHandoffSession] {
        browserHandoff?.waitingSessions ?? []
    }

    private var authIssues: [MobileSubscriptionAuthItem] {
        browserHandoff?.authIssues ?? []
    }

    private var hasAnyNotice: Bool {
        inboxTotalCount > 0 || !pendingReplies.isEmpty || !waitingSessions.isEmpty || !authIssues.isEmpty
    }

    private var pendingPillTitle: String {
        if pendingReplies.count == 1 {
            if let project = pendingReplies[0].projectId, !project.isEmpty {
                return "1 Question · \(project)"
            }
            return "1 Question waiting"
        }
        return "\(pendingReplies.count) Questions"
    }

    var body: some View {
        if hasAnyNotice {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    if !pendingReplies.isEmpty {
                        NoticePillButton(
                            systemImage: "questionmark.circle.fill",
                            title: pendingPillTitle,
                            tint: .orange,
                            prominent: true,
                            showChevron: true,
                            accessibilityLabel: "\(pendingReplies.count) pending question\(pendingReplies.count == 1 ? "" : "s") awaiting your reply",
                            action: onOpenPending
                        )
                    }

                    if let handoff = browserHandoff, !waitingSessions.isEmpty {
                        let first = waitingSessions[0]
                        NoticePillButton(
                            systemImage: "safari.fill",
                            title: waitingSessions.count == 1
                                ? "Sign-in ready"
                                : "\(waitingSessions.count) Sign-ins ready",
                            tint: .orange,
                            prominent: true,
                            showChevron: true,
                            accessibilityLabel: "Open waiting browser sign-in handoff",
                            action: {
                                if waitingSessions.count == 1 {
                                    handoff.openSession(first)
                                } else {
                                    handoff.showAuthSheet = true
                                }
                            }
                        )
                    }

                    if inboxTotalCount > 0 {
                        NoticePillButton(
                            systemImage: "rectangle.stack.fill",
                            title: "\(inboxTotalCount) Inbox",
                            tint: .orange,
                            prominent: false,
                            showChevron: true,
                            accessibilityLabel: "Open Inbox Reels with \(inboxTotalCount) item\(inboxTotalCount == 1 ? "" : "s")",
                            action: onOpenInbox
                        )
                    }

                    if let handoff = browserHandoff, waitingSessions.isEmpty, !authIssues.isEmpty {
                        NoticePillButton(
                            systemImage: "person.badge.key.fill",
                            title: authIssues.count == 1
                                ? "1 Harness sign-in"
                                : "\(authIssues.count) Harness sign-ins",
                            tint: .yellow,
                            prominent: false,
                            showChevron: true,
                            accessibilityLabel: "\(authIssues.count) harness sign-in issue\(authIssues.count == 1 ? "" : "s")",
                            action: {
                                handoff.showAuthSheet = true
                            }
                        )
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
            }
            .background(Color(red: 0.06, green: 0.075, blue: 0.11))
            .overlay(alignment: .bottom) {
                Rectangle()
                    .fill(Color.white.opacity(0.08))
                    .frame(height: 1)
            }
        }
    }
}

private struct NoticePillButton: View {
    let systemImage: String
    let title: String
    let tint: Color
    let prominent: Bool
    let showChevron: Bool
    let accessibilityLabel: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: systemImage)
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(tint)
                    .accessibilityHidden(true)
                Text(title)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(prominent ? tint : .primary)
                    .lineLimit(1)
                if showChevron {
                    Image(systemName: "chevron.right")
                        .font(.caption2.weight(.bold))
                        .foregroundStyle(tint.opacity(0.85))
                        .accessibilityHidden(true)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(
                tint.opacity(prominent ? 0.18 : 0.1),
                in: Capsule()
            )
            .overlay(
                Capsule()
                    .stroke(tint.opacity(prominent ? 0.45 : 0.24), lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
        .accessibilityLabel(accessibilityLabel)
    }
}

/// Dedicated sheet presenting pending reply prompts without crowding the Chat timeline.
private struct PendingRepliesSheetView: View {
    let items: [MobilePendingReply]
    let onChoose: (String, String) -> Void
    let onAnswerQuestion: (String, [MobileQuestionAnswer]) -> Void
    let onDismissQuestion: (String, String?) -> Void
    let onDiscussQuestionDirect: (MobileQuestionPrompt, String) -> Void
    let onDiscussQuestionAside: (MobileQuestionPrompt, String) -> Void
    let onDiscussAside: (MobilePendingReply) -> Void
    let onOpenInboxReels: () -> Void

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Group {
                if items.isEmpty {
                    ContentUnavailableView(
                        "All Caught Up",
                        systemImage: "checkmark.circle",
                        description: Text("No questions are currently waiting for your reply.")
                    )
                } else {
                    ScrollView {
                        LazyVStack(spacing: 12) {
                            ForEach(items, id: \.messageId) { item in
                                if let prompt = item.questionPrompt {
                                    QuestionPromptCardView(
                                        prompt: prompt,
                                        onAnswer: onAnswerQuestion,
                                        onDismiss: onDismissQuestion,
                                        onDiscussDirect: { p in
                                            onDiscussQuestionDirect(p, item.messageId)
                                        },
                                        onDiscussAside: { p in
                                            onDiscussQuestionAside(p, item.messageId)
                                        }
                                    )
                                } else {
                                    PlainPendingReplyCard(
                                        item: item,
                                        onChoose: { choice in
                                            onChoose(item.messageId, choice)
                                        },
                                        onDiscussAside: {
                                            onDiscussAside(item)
                                        }
                                    )
                                }
                            }
                        }
                        .padding(14)
                    }
                }
            }
            .background(Color(red: 0.04, green: 0.055, blue: 0.08))
            .navigationTitle(items.count == 1 ? "1 Question Waiting" : "\(items.count) Questions Waiting")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Inbox Reels", action: onOpenInboxReels)
                        .tint(.orange)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .onChange(of: items.isEmpty) { _, isEmpty in
                if isEmpty {
                    dismiss()
                }
            }
        }
    }
}

private struct PlainPendingReplyCard: View {
    let item: MobilePendingReply
    let onChoose: (String) -> Void
    let onDiscussAside: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Image(systemName: "questionmark.circle.fill")
                    .foregroundStyle(.orange)
                    .accessibilityHidden(true)
                Text(headerText)
                    .font(.caption.weight(.bold))
                    .foregroundStyle(.orange)
                Spacer(minLength: 6)
                Button(action: onDiscussAside) {
                    Label("Aside", systemImage: "bubble.left.and.text.bubble.right")
                        .font(.caption2.weight(.semibold))
                }
                .buttonStyle(.bordered)
                .tint(.cyan)
                .controlSize(.mini)
            }

            Text(item.question ?? item.content)
                .font(.subheadline)
                .foregroundStyle(.primary)

            if !item.choices.isEmpty {
                VStack(spacing: 6) {
                    ForEach(item.choices, id: \.self) { choice in
                        Button {
                            onChoose(choice)
                        } label: {
                            Text(choice)
                                .font(.footnote.weight(.semibold))
                                .frame(maxWidth: .infinity)
                                .multilineTextAlignment(.center)
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                        .controlSize(.small)
                    }
                }
            }
        }
        .padding(12)
        .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(Color.orange.opacity(0.35), lineWidth: 1)
        )
    }

    private var headerText: String {
        let prefix = item.projectId.map { "[\($0)] " } ?? ""
        return prefix + (item.title ?? item.kind.capitalized)
    }
}

private struct MessageBubbleRow: View {
    let message: MobileChatMessage
    let artifactStore: ArtifactStore
    let onRetry: () -> Void
    let onAnswerQuestion: (String, [MobileQuestionAnswer]) -> Void
    let onDismissQuestion: (String, String?) -> Void
    let onDiscussMessage: () -> Void
    let onDiscussQuestionDirect: (MobileQuestionPrompt) -> Void
    let onDiscussQuestionAside: (MobileQuestionPrompt) -> Void

    private var isUser: Bool {
        message.senderKind == .user
    }

    var body: some View {
        HStack {
            if isUser { Spacer(minLength: 42) }

            VStack(alignment: isUser ? .trailing : .leading, spacing: 5) {
                VStack(alignment: .leading, spacing: 8) {
                    if isUser {
                        Text(message.content)
                            .font(.body)
                            .foregroundStyle(.white)
                            .textSelection(.enabled)
                    } else {
                        MarkdownContentView(content: message.content)
                    }

                    ForEach(message.receipts, id: \.receiptKey) { receipt in
                        QueueReceiptCardView(receipt: receipt)
                    }

                    ForEach(Array(message.artifactGalleries.enumerated()), id: \.offset) { _, gallery in
                        ArtifactGalleryCardView(gallery: gallery, artifactStore: artifactStore)
                    }

                    ForEach(message.questionPrompts, id: \.promptId) { prompt in
                        QuestionPromptCardView(
                            prompt: prompt,
                            onAnswer: onAnswerQuestion,
                            onDismiss: onDismissQuestion,
                            onDiscussDirect: onDiscussQuestionDirect,
                            onDiscussAside: onDiscussQuestionAside
                        )
                    }
                }
                .padding(.horizontal, 13)
                .padding(.vertical, 10)
                .background(bubbleColor, in: RoundedRectangle(cornerRadius: 16))
                .overlay(
                    RoundedRectangle(cornerRadius: 16)
                        .stroke(Color.white.opacity(isUser ? 0 : 0.09), lineWidth: 1)
                )

                MessageMetaFooter(
                    message: message,
                    onRetry: onRetry,
                    onDiscussAside: onDiscussMessage
                )
            }

            if !isUser { Spacer(minLength: 24) }
        }
    }

    private var bubbleColor: Color {
        isUser
            ? Color(red: 0.145, green: 0.388, blue: 0.922)
            : Color(red: 0.09, green: 0.11, blue: 0.165)
    }
}

private struct MessageMetaFooter: View {
    let message: MobileChatMessage
    let onRetry: () -> Void
    let onDiscussAside: () -> Void

    var body: some View {
        HStack(spacing: 6) {
            switch message.deliveryState {
            case .sending:
                Text("Sending…")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            case .failed(let reason):
                Text("Failed: \(reason)")
                    .font(.caption2)
                    .foregroundStyle(.red)
                    .lineLimit(1)
                Button("Retry", action: onRetry)
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.orange)
            case .sent:
                if let procErr = message.processingError, !procErr.isEmpty {
                    VStack(alignment: .trailing, spacing: 2) {
                        Text("Failed (\(message.failedStage ?? "processing")): \(procErr)")
                            .font(.caption2)
                            .foregroundStyle(.red)
                        if let hint = message.actionableHint, !hint.isEmpty {
                            Text(hint)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        if message.retryable {
                            Button("Retry", action: onRetry)
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(.orange)
                        }
                    }
                } else {
                    Text(formattedTime)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                    if let project = message.projectId, !project.isEmpty {
                        Text("· \(project)")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                    if message.requiresReply {
                        Text("· awaiting reply")
                            .font(.caption2)
                            .foregroundStyle(.orange)
                    }
                }
                Button("Aside", action: onDiscussAside)
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.cyan)
                    .accessibilityLabel("Discuss this message in a read-only Aside")
            }
        }
        .padding(.horizontal, 4)
    }

    private var formattedTime: String {
        let date = Date(timeIntervalSince1970: TimeInterval(message.createdAtEpochMs) / 1000.0)
        return date.formatted(date: .omitted, time: .shortened)
    }
}

private struct ActivityPillView: View {
    let activity: MobileChatActivity

    var body: some View {
        Group {
            if let label = activityText {
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.mini)
                        .tint(.orange)
                    Text(label)
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .lineLimit(1)
                    Spacer()
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 6)
                .background(Color.orange.opacity(0.1))
            }
        }
        .animation(.easeInOut(duration: 0.18), value: activity)
    }

    private var activityText: String? {
        switch activity {
        case .idle:
            return nil
        case .buffering(let count):
            return "Buffering burst (\(count))…"
        case .thinking(let summary):
            return summary.isEmpty ? "Thinking…" : "Thinking: \(summary)"
        case .composing:
            return "Composing reply…"
        case .failed:
            return nil
        }
    }
}

private struct WorkerTargetBarView: View {
    let workers: [MobileWorkerHost]
    let selectedWorker: String?
    let onSelect: (String?) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                Text("Node:")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)

                WorkerChipButton(
                    title: "Auto",
                    isOnline: nil,
                    isSelected: selectedWorker == nil,
                    onTap: { onSelect(nil) }
                )

                ForEach(workers, id: \.nodeId) { worker in
                    let badge = worker.platformBadge.isEmpty
                        ? (worker.role == "leader" ? " (leader)" : "")
                        : " · \(worker.platformBadge)"
                    WorkerChipButton(
                        title: "\(worker.label)\(badge)",
                        isOnline: worker.online,
                        isSelected: selectedWorker == worker.label,
                        onTap: { onSelect(worker.label) }
                    )
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
        }
        .background(Color(red: 0.075, green: 0.095, blue: 0.14))
    }
}

private struct WorkerChipButton: View {
    let title: String
    let isOnline: Bool?
    let isSelected: Bool
    let onTap: () -> Void

    var body: some View {
        Button(action: onTap) {
            HStack(spacing: 5) {
                if let online = isOnline {
                    Circle()
                        .fill(online ? Color.green : Color.gray)
                        .frame(width: 6, height: 6)
                        .accessibilityHidden(true)
                }
                Text(title)
                    .font(.caption.weight(.semibold))
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 4)
            .background(
                isSelected ? Color.orange.opacity(0.2) : Color.white.opacity(0.06),
                in: Capsule()
            )
            .overlay(
                Capsule()
                    .stroke(isSelected ? Color.orange.opacity(0.65) : Color.white.opacity(0.1), lineWidth: 1)
            )
            .foregroundStyle(isSelected ? Color.orange : Color.secondary)
        }
        .buttonStyle(.plain)
    }
}

private struct ComposerBarView: View {
    @Binding var text: String
    @FocusState.Binding var isFocused: Bool
    let onSend: () -> Void

    private var canSend: Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("Message Anvil…", text: $text, axis: .vertical)
                .lineLimit(1...5)
                .focused($isFocused)
                .padding(.horizontal, 14)
                .padding(.vertical, 9)
                .background(Color(red: 0.04, green: 0.055, blue: 0.08), in: RoundedRectangle(cornerRadius: 20))
                .overlay(
                    RoundedRectangle(cornerRadius: 20)
                        .stroke(Color.white.opacity(0.12), lineWidth: 1)
                )

            Button(action: onSend) {
                Image(systemName: "arrow.up.circle.fill")
                    .font(.system(size: 32))
                    .foregroundStyle(canSend ? .orange : .gray.opacity(0.45))
            }
            .disabled(!canSend)
            .accessibilityLabel("Send message")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Color(red: 0.08, green: 0.1, blue: 0.145))
    }
}

private struct LoadOlderButton: View {
    let isLoading: Bool
    let onTap: () -> Void

    var body: some View {
        Button(action: onTap) {
            if isLoading {
                ProgressView()
                    .controlSize(.small)
            } else {
                Text("Load earlier messages")
                    .font(.caption.weight(.semibold))
            }
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .disabled(isLoading)
    }
}

private struct EmptyTimelinePlaceholder: View {
    let phase: MobileConnectionPhase

    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "bubble.left.and.bubble.right")
                .font(.largeTitle)
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text(phase == .connected ? "Connected to Anvil" : "Connecting to daemon…")
                .font(.headline)
            Text("Send a message below to talk with your elected leader daemon.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .padding(.vertical, 60)
        .padding(.horizontal, 24)
    }
}

private struct AuthErrorBanner: View {
    let message: String
    let onRepair: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "lock.slash.fill")
                .foregroundStyle(.red)
            Text(message)
                .font(.caption)
                .foregroundStyle(.primary)
            Spacer()
            Button("Re-pair", action: onRepair)
                .buttonStyle(.borderedProminent)
                .tint(.red)
                .controlSize(.mini)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Color.red.opacity(0.15))
    }
}

private struct DaemonInfoSheet: View {
    let store: ChatStore
    let liveIsoURL: String
    let startAddingEndpoint: Bool
    let onReconnect: () -> Void
    let onUnpair: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var showAddForm = false
    @State private var newLabel = ""
    @State private var newURL = ""
    @State private var editingEndpoint: SavedEndpoint? = nil
    @State private var editLabel = ""
    @State private var editURL = ""

    private var selectedEndpointID: Binding<String> {
        Binding(
            get: { store.activeEndpoint?.id ?? store.savedEndpoints.first?.id ?? "" },
            set: { nextID in
                guard let match = store.savedEndpoints.first(where: { $0.id == nextID }) else { return }
                let normTarget = SavedEndpoint.normalizedURL(match.url).lowercased()
                let normCurrent = SavedEndpoint.normalizedURL(store.serverURL).lowercased()
                if normTarget != normCurrent {
                    store.switchEndpoint(to: match.url)
                }
            }
        )
    }

    private var stateDotColor: Color {
        switch store.connectionPhase {
        case .connected: return .green
        case .connecting, .reconnecting: return .orange
        case .disconnected, .authFailed: return .red
        }
    }

    private var stateDisplayText: String {
        switch store.connectionPhase {
        case .connected: return "Connected"
        case .connecting: return "Connecting…"
        case .reconnecting: return "Reconnecting…"
        case .disconnected: return "Disconnected"
        case .authFailed: return "Auth Failed"
        }
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    if store.savedEndpoints.count >= 2 && store.savedEndpoints.count <= 3 {
                        Picker("Active Endpoint", selection: selectedEndpointID) {
                            ForEach(store.savedEndpoints) { endpoint in
                                Text(endpoint.label).tag(endpoint.id)
                            }
                        }
                        .pickerStyle(.segmented)
                        .listRowInsets(EdgeInsets(top: 8, leading: 16, bottom: 8, trailing: 16))
                    }

                    ForEach(store.savedEndpoints) { endpoint in
                        let isActive = SavedEndpoint.normalizedURL(endpoint.url).lowercased()
                            == SavedEndpoint.normalizedURL(store.serverURL).lowercased()
                        Button {
                            if !isActive {
                                store.switchEndpoint(to: endpoint.url)
                            }
                        } label: {
                            HStack(spacing: 10) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(endpoint.label)
                                        .font(.body.weight(isActive ? .semibold : .regular))
                                        .foregroundStyle(.primary)
                                    Text(endpoint.url)
                                        .font(.caption.monospaced())
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                }
                                Spacer(minLength: 8)
                                if isActive {
                                    Image(systemName: "checkmark.circle.fill")
                                        .foregroundStyle(stateDotColor)
                                        .accessibilityLabel("Active endpoint")
                                }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                            if store.savedEndpoints.count > 1 {
                                Button(role: .destructive) {
                                    store.removeEndpoint(id: endpoint.id)
                                } label: {
                                    Label("Delete", systemImage: "trash")
                                }
                            }
                            Button {
                                editingEndpoint = endpoint
                                editLabel = endpoint.label
                                editURL = endpoint.url
                            } label: {
                                Label("Edit", systemImage: "pencil")
                            }
                            .tint(.blue)
                        }
                    }

                    DisclosureGroup(
                        store.savedEndpoints.count <= 1 ? "Add Alternate Endpoint" : "Add Endpoint",
                        isExpanded: $showAddForm
                    ) {
                        TextField("Label (e.g. Home LAN, VPN)", text: $newLabel)
                        TextField("Daemon URL (e.g. http://host:4180)", text: $newURL)
                            .keyboardType(.URL)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        Button {
                            if store.saveEndpoint(label: newLabel, url: newURL, connectImmediately: true) {
                                newLabel = ""
                                newURL = ""
                                showAddForm = false
                            }
                        } label: {
                            HStack {
                                Spacer()
                                Text("Save & Connect")
                                    .fontWeight(.semibold)
                                Spacer()
                            }
                        }
                        .disabled(newURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }

                    if let err = store.endpointError, !err.isEmpty {
                        Label(err, systemImage: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(.red)
                    }
                } header: {
                    Text("Daemon Endpoints")
                } footer: {
                    Text("Switch between saved local and remote endpoints while keeping your paired device token. Swipe any saved endpoint to edit or delete.")
                }

                Section("Connection") {
                    LabeledContent("Target Daemon", value: store.serverURL.isEmpty ? "-" : store.serverURL)
                    LabeledContent("Live Iso", value: liveIsoURL)
                    LabeledContent("Device", value: store.deviceLabel)
                    LabeledContent("Profile", value: store.activeProfileName.isEmpty ? "Main" : store.activeProfileName)
                    LabeledContent("State") {
                        HStack(spacing: 6) {
                            Circle()
                                .fill(stateDotColor)
                                .frame(width: 8, height: 8)
                                .accessibilityHidden(true)
                            Text(stateDisplayText)
                        }
                    }
                }

                if let c = store.cluster {
                    Section("Cluster Topology") {
                        LabeledContent("Connected Node", value: "\(c.nodeLabel) (\(c.role))")
                        LabeledContent(
                            "Elected Leader",
                            value: c.role == "leader"
                                ? "\(c.nodeLabel) (this node)"
                                : (c.leaderLabel ?? c.leaderAddr ?? "-")
                        )
                        LabeledContent("Term / Cursor", value: "t\(c.term):s\(c.headSeq)")
                        LabeledContent("Mesh", value: "\(c.meshProvider) (\(c.meshOnline ? "online" : "offline"))")
                        LabeledContent("LLM", value: "\(c.llmProvider) / \(c.llmModel)")
                    }
                }

                Section("Push Notifications") {
                    LabeledContent("APNs Status") {
                        Text(store.pushStatus?.apnsConfigured == true ? "Direct APNs Live" : "Local Fallback")
                            .foregroundStyle(store.pushStatus?.apnsConfigured == true ? Color.green : Color.orange)
                    }
                    Button {
                        dismiss()
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(350))
                            store.showPushSettingsSheet = true
                        }
                    } label: {
                        Label("Configure Inbox Push Alerts…", systemImage: "bell.badge.fill")
                    }
                    .tint(.orange)
                }

                Section {
                    Button("Reconnect & Sync", action: onReconnect)
                    Button("Disconnect & Unpair Device", role: .destructive, action: onUnpair)
                }
            }
            .navigationTitle("Daemon Info")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .onAppear {
                if startAddingEndpoint || (store.savedEndpoints.count <= 1 && store.connectionPhase != .connected) {
                    showAddForm = true
                }
            }
            .sheet(item: $editingEndpoint) { endpoint in
                NavigationStack {
                    Form {
                        Section("Edit Endpoint") {
                            TextField("Label", text: $editLabel)
                            TextField("Daemon URL", text: $editURL)
                                .keyboardType(.URL)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }
                        if let err = store.endpointError, !err.isEmpty {
                            Section {
                                Label(err, systemImage: "exclamationmark.triangle.fill")
                                    .foregroundStyle(.red)
                            }
                        }
                    }
                    .navigationTitle("Edit Endpoint")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Cancel") {
                                editingEndpoint = nil
                            }
                        }
                        ToolbarItem(placement: .confirmationAction) {
                            Button("Save") {
                                if store.updateEndpoint(id: endpoint.id, label: editLabel, url: editURL) {
                                    editingEndpoint = nil
                                }
                            }
                            .disabled(editURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }
                }
                .presentationDetents([.medium])
            }
        }
    }
}
