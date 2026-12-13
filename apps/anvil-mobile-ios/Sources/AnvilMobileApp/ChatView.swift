import SwiftUI

struct ChatView: View {
    let store: ChatStore

    @State private var showInfoSheet = false
    @State private var showLiveIso = false
    @FocusState private var composerFocused: Bool

    private let bottomAnchorID = "chat-bottom-anchor"

    private var liveIsoURL: URL? {
        guard let components = URLComponents(string: store.serverURL),
              let host = components.host, !host.isEmpty else {
            return URL(string: "http://anvil-agents.hazyforge.private:4177/live")
        }
        var iso = URLComponents()
        iso.scheme = components.scheme ?? "http"
        iso.host = host
        iso.port = 4177
        iso.path = "/live"
        return iso.url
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
            Group {
                if showLiveIso, let isoURL = liveIsoURL {
                    LiveIsoWebView(url: isoURL)
                } else {
                    VStack(spacing: 0) {
                if !visiblePendingReplies.isEmpty {
                    PendingRepliesStripView(
                        items: visiblePendingReplies,
                        onChoose: { messageID, choice in
                            store.replyToPending(messageID: messageID, replyText: choice)
                        }
                    )
                }

                if let sync = store.syncProgress, sync.isSyncing {
                    SyncProgressBannerView(progress: sync)
                }

                if store.connectionPhase == .authFailed {
                    AuthErrorBanner(
                        message: store.lastError ?? "Device token revoked.",
                        onRepair: { store.unpair() }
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
                                        onRetry: { store.retryFailedMessage(localID: message.id) },
                                        onAnswerQuestion: { promptID, answers in
                                            store.answerQuestion(promptID: promptID, answers: answers)
                                        },
                                        onDismissQuestion: { promptID, reason in
                                            store.dismissQuestion(promptID: promptID, reason: reason)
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
                }
            }
            .background(Color(red: 0.04, green: 0.055, blue: 0.08))
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        composerFocused = false
                        showLiveIso.toggle()
                    } label: {
                        Label(
                            showLiveIso ? "Chat" : "Live Iso",
                            systemImage: showLiveIso ? "bubble.left.and.bubble.right" : "cube.transparent"
                        )
                        .labelStyle(.titleAndIcon)
                        .font(.caption.weight(.semibold))
                    }
                    .tint(showLiveIso ? .orange : .primary)
                    .accessibilityLabel(showLiveIso ? "Switch to Chat" : "Open Live Isometric View")
                }
                ToolbarItem(placement: .principal) {
                    TopologyHeaderView(
                        phase: store.connectionPhase,
                        cluster: store.cluster,
                        activeProfileName: store.activeProfileName
                    )
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        store.refreshStatus()
                        showInfoSheet = true
                    } label: {
                        Image(systemName: "info.circle")
                    }
                    .accessibilityLabel("Daemon and cluster details")
                }
            }
            .navigationBarTitleDisplayMode(.inline)
            .sheet(isPresented: $showInfoSheet) {
                DaemonInfoSheet(
                    serverURL: store.serverURL,
                    liveIsoURL: liveIsoURL?.absoluteString ?? "-",
                    deviceLabel: store.deviceLabel,
                    activeProfileName: store.activeProfileName,
                    phase: store.connectionPhase,
                    cluster: store.cluster,
                    onReconnect: {
                        showInfoSheet = false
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

    var body: some View {
        VStack(spacing: 1) {
            HStack(spacing: 6) {
                Circle()
                    .fill(dotColor)
                    .frame(width: 8, height: 8)
                    .accessibilityHidden(true)
                Text("Anvil Agents")
                    .font(.headline)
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

private struct PendingRepliesStripView: View {
    let items: [MobilePendingReply]
    let onChoose: (String, String) -> Void

    var body: some View {
        VStack(spacing: 8) {
            ForEach(items, id: \.messageId) { item in
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Image(systemName: "questionmark.circle.fill")
                            .foregroundStyle(.orange)
                            .accessibilityHidden(true)
                        Text(headerText(for: item))
                            .font(.caption.weight(.bold))
                            .foregroundStyle(.orange)
                        Spacer()
                    }

                    Text(item.question ?? item.content)
                        .font(.subheadline)
                        .foregroundStyle(.primary)

                    if !item.choices.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 8) {
                                ForEach(item.choices, id: \.self) { choice in
                                    Button(choice) {
                                        onChoose(item.messageId, choice)
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .tint(.orange)
                                    .controlSize(.small)
                                }
                            }
                        }
                    }
                }
                .padding(10)
                .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 12))
                .overlay(
                    RoundedRectangle(cornerRadius: 12)
                        .stroke(Color.orange.opacity(0.35), lineWidth: 1)
                )
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Color.black.opacity(0.25))
    }

    private func headerText(for item: MobilePendingReply) -> String {
        let prefix = item.projectId.map { "[\($0)] " } ?? ""
        return prefix + (item.title ?? item.kind.capitalized)
    }
}

private struct MessageBubbleRow: View {
    let message: MobileChatMessage
    let onRetry: () -> Void
    let onAnswerQuestion: (String, [MobileQuestionAnswer]) -> Void
    let onDismissQuestion: (String, String?) -> Void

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
                        MarkdownTextView(content: message.content)
                    }

                    ForEach(message.receipts, id: \.receiptKey) { receipt in
                        QueueReceiptCardView(receipt: receipt)
                    }

                    ForEach(message.questionPrompts, id: \.promptId) { prompt in
                        QuestionPromptCardView(
                            prompt: prompt,
                            onAnswer: onAnswerQuestion,
                            onDismiss: onDismissQuestion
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

                MessageMetaFooter(message: message, onRetry: onRetry)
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

private struct MarkdownTextView: View {
    let content: String

    var body: some View {
        if let attributed = try? AttributedString(
            markdown: content,
            options: AttributedString.MarkdownParsingOptions(
                interpretedSyntax: .inlineOnlyPreservingWhitespace
            )
        ) {
            Text(attributed)
                .font(.body)
                .foregroundStyle(.primary)
                .textSelection(.enabled)
        } else {
            Text(content)
                .font(.body)
                .foregroundStyle(.primary)
                .textSelection(.enabled)
        }
    }
}

private struct MessageMetaFooter: View {
    let message: MobileChatMessage
    let onRetry: () -> Void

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
    let serverURL: String
    let liveIsoURL: String
    let deviceLabel: String
    let activeProfileName: String
    let phase: MobileConnectionPhase
    let cluster: MobileClusterSummary?
    let onReconnect: () -> Void
    let onUnpair: () -> Void

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section("Connection") {
                    LabeledContent("Target Daemon", value: serverURL.isEmpty ? "-" : serverURL)
                    LabeledContent("Live Iso", value: liveIsoURL)
                    LabeledContent("Device", value: deviceLabel)
                    LabeledContent("Profile", value: activeProfileName.isEmpty ? "Main" : activeProfileName)
                    LabeledContent("State", value: "\(phase)")
                }

                if let c = cluster {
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
        }
    }
}
