import SwiftUI

/// Full-screen Reels-style vertical swipe Execution Inbox for rapid mobile triage.
/// Swipe up/down to snap cleanly between curated Inbox cards while keeping both
/// Direct Discuss (owning agent) and Aside Advisor (omniscient read-only) one tap away.
struct InboxReelsView: View {
    let store: ChatStore

    @State private var selectedCategory: String = "all"
    @State private var scrolledEntryID: String? = nil
    @State private var showCuratedSheet: Bool = false
    @State private var hasSwipedOnce: Bool = false

    private static let categoryMeta: [(id: String, label: String)] = [
        ("all", "All"),
        ("question_awaiting_answer", "Questions"),
        ("blocked_agent", "Blocked"),
        ("failed_task", "Failed"),
        ("conflicting_change", "Conflicts"),
        ("decision_awaiting_approval", "Approvals"),
        ("completed_awaiting_inspection", "Review"),
        ("agent_waiting_resources", "Resources"),
    ]

    private var allEntries: [MobileInboxEntry] {
        store.executionInbox?.entries ?? []
    }

    private var filteredEntries: [MobileInboxEntry] {
        if selectedCategory == "all" {
            return allEntries
        }
        return allEntries.filter { $0.category == selectedCategory }
    }

    private var currentIndex: Int {
        guard let scrolledEntryID,
              let idx = filteredEntries.firstIndex(where: { $0.id == scrolledEntryID }) else {
            return 0
        }
        return idx
    }

    private var curatedCount: Int {
        store.executionInbox?.curatedEntries.count ?? 0
    }

    var body: some View {
        ZStack(alignment: .top) {
            Color(red: 0.035, green: 0.048, blue: 0.072)
                .ignoresSafeArea()

            VStack(spacing: 0) {
                topBar

                if store.executionInbox == nil && store.connectionPhase == .connected {
                    Spacer()
                    VStack(spacing: 12) {
                        ProgressView()
                            .tint(.orange)
                        Text("Loading Execution Inbox…")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                } else if filteredEntries.isEmpty {
                    InboxZeroReelsView(
                        isFiltered: selectedCategory != "all",
                        totalAllCount: allEntries.count,
                        addressedCount: store.inboxAddressedCount,
                        curatedCount: curatedCount,
                        onShowAll: { selectedCategory = "all" },
                        onRefresh: { store.refreshInbox() },
                        onOpenCurated: { showCuratedSheet = true }
                    )
                } else {
                    ScrollView(.vertical) {
                        LazyVStack(spacing: 0) {
                            ForEach(filteredEntries, id: \.id) { entry in
                                let idx = filteredEntries.firstIndex(where: { $0.id == entry.id }) ?? 0
                                InboxReelCardPage(
                                    entry: entry,
                                    index: idx,
                                    totalCount: filteredEntries.count,
                                    isBusy: store.inboxBusyEntryId == entry.id,
                                    discussTurnCount: (store.discussTurnsByEntry[entry.id] ?? []).count,
                                    showSwipeCue: !hasSwipedOnce && idx == 0 && filteredEntries.count > 1,
                                    onAnswerQuestion: { promptID, answers in
                                        store.answerInboxQuestion(promptID: promptID, answers: answers)
                                    },
                                    onDismissQuestion: { promptID, reason in
                                        store.dismissQuestion(promptID: promptID, reason: reason)
                                        store.inboxAddressedCount += 1
                                        store.showInboxToast("Question dismissed.")
                                    },
                                    onReplyPending: { replyText in
                                        store.replyToInboxPending(entry: entry, replyText: replyText)
                                    },
                                    onExecuteAction: { action, note in
                                        store.executeInboxAction(
                                            entryId: entry.id,
                                            actionKind: action.kind,
                                            payloadJson: action.payloadJson,
                                            note: note
                                        )
                                    },
                                    onOpenDirectDiscuss: {
                                        store.openDiscussForInboxEntry(entry, mode: .direct)
                                    },
                                    onOpenAsideDiscuss: {
                                        store.openDiscussForInboxEntry(entry, mode: .aside)
                                    },
                                    onSnooze: {
                                        store.snoozeInboxEntry(entry)
                                    },
                                    onDismiss: {
                                        store.dismissInboxEntry(entry)
                                    },
                                    onJumpPrev: idx > 0 ? {
                                        withAnimation(.snappy(duration: 0.28)) {
                                            scrolledEntryID = filteredEntries[idx - 1].id
                                        }
                                    } : nil,
                                    onJumpNext: idx + 1 < filteredEntries.count ? {
                                        withAnimation(.snappy(duration: 0.28)) {
                                            scrolledEntryID = filteredEntries[idx + 1].id
                                        }
                                    } : nil
                                )
                                .containerRelativeFrame([.horizontal, .vertical])
                                .id(entry.id)
                            }
                        }
                        .scrollTargetLayout()
                    }
                    .scrollTargetBehavior(.paging)
                    .scrollIndicators(.hidden)
                    .scrollPosition(id: $scrolledEntryID)
                    .scrollDismissesKeyboard(.interactively)
                    .sensoryFeedback(.selection, trigger: scrolledEntryID)
                    .sensoryFeedback(.success, trigger: store.inboxAddressedCount)
                }
            }

            if let toast = store.inboxToast {
                VStack {
                    Spacer()
                    HStack(spacing: 8) {
                        Image(systemName: toast.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                            .foregroundStyle(toast.isError ? Color.red : Color.green)
                        Text(toast.text)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.primary)
                            .lineLimit(2)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(.ultraThinMaterial, in: Capsule())
                    .overlay(
                        Capsule()
                            .stroke((toast.isError ? Color.red : Color.green).opacity(0.45), lineWidth: 1)
                    )
                    .padding(.horizontal, 18)
                    .padding(.bottom, 16)
                }
                .transition(.move(edge: .bottom).combined(with: .opacity))
                .allowsHitTesting(false)
            }
        }
        .animation(.easeInOut(duration: 0.2), value: store.inboxToast)
        .onAppear {
            store.refreshInbox()
            syncInitialOrFocusedEntry()
            PushNotificationManager.shared.activeForegroundEntryId = scrolledEntryID
        }
        .onDisappear {
            PushNotificationManager.shared.activeForegroundEntryId = nil
        }
        .onChange(of: scrolledEntryID) { oldVal, newVal in
            if oldVal != nil && newVal != nil && oldVal != newVal {
                hasSwipedOnce = true
            }
            PushNotificationManager.shared.activeForegroundEntryId = newVal
        }
        .onChange(of: store.focusedInboxEntryId) { _, targetId in
            guard let targetId, !targetId.isEmpty else { return }
            selectedCategory = "all"
            if allEntries.contains(where: { $0.id == targetId }) {
                withAnimation(.snappy(duration: 0.28)) {
                    scrolledEntryID = targetId
                }
                store.focusedInboxEntryId = nil
            }
        }
        .onChange(of: filteredEntries.map(\.id)) { oldIds, newIds in
            if let focused = store.focusedInboxEntryId, newIds.contains(focused) {
                withAnimation(.snappy(duration: 0.28)) {
                    scrolledEntryID = focused
                }
                store.focusedInboxEntryId = nil
                return
            }
            if let cur = scrolledEntryID, newIds.contains(cur) {
                return
            }
            if let cur = scrolledEntryID, let prevIdx = oldIds.firstIndex(of: cur), !newIds.isEmpty {
                let nextIdx = min(prevIdx, newIds.count - 1)
                withAnimation(.snappy(duration: 0.26)) {
                    scrolledEntryID = newIds[nextIdx]
                }
            } else {
                scrolledEntryID = newIds.first
            }
        }
        .onChange(of: selectedCategory) { _, _ in
            scrolledEntryID = filteredEntries.first?.id
        }
        .sheet(isPresented: $showCuratedSheet) {
            StewardCuratedSheetView(
                entries: store.executionInbox?.curatedEntries ?? [],
                stewardStatus: store.executionInbox?.stewardStatus,
                onRestore: { entryId in
                    store.restoreInboxCuration(entryId: entryId)
                }
            )
        }
    }

    private func syncInitialOrFocusedEntry() {
        if let focused = store.focusedInboxEntryId, !focused.isEmpty {
            selectedCategory = "all"
            if allEntries.contains(where: { $0.id == focused }) {
                scrolledEntryID = focused
                store.focusedInboxEntryId = nil
                return
            }
        }
        if scrolledEntryID == nil || !filteredEntries.contains(where: { $0.id == scrolledEntryID }) {
            scrolledEntryID = filteredEntries.first?.id
        }
    }

    private var topBar: some View {
        VStack(spacing: 8) {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 6) {
                        Text("Inbox Reels")
                            .font(.headline.weight(.bold))
                            .foregroundStyle(.primary)
                        if !filteredEntries.isEmpty {
                            Text("\(min(currentIndex + 1, filteredEntries.count))/\(filteredEntries.count)")
                                .font(.caption2.weight(.bold).monospacedDigit())
                                .padding(.horizontal, 7)
                                .padding(.vertical, 2)
                                .background(Color.orange.opacity(0.22), in: Capsule())
                                .foregroundStyle(.orange)
                        }
                        if store.inboxAddressedCount > 0 {
                            Text("✓ \(store.inboxAddressedCount)")
                                .font(.caption2.weight(.bold).monospacedDigit())
                                .padding(.horizontal, 7)
                                .padding(.vertical, 2)
                                .background(Color.green.opacity(0.2), in: Capsule())
                                .foregroundStyle(.green)
                        }
                    }
                    if let summary = store.executionInbox?.stewardStatus?.lastSummary, !summary.isEmpty {
                        Text("✦ \(summary)")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }

                Spacer(minLength: 4)

                HStack(spacing: 6) {
                    if curatedCount > 0 {
                        Button {
                            showCuratedSheet = true
                        } label: {
                            HStack(spacing: 3) {
                                Image(systemName: "sparkles.rectangle.stack")
                                Text("\(curatedCount)")
                                    .font(.caption2.weight(.bold))
                            }
                            .font(.caption)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 6)
                            .background(Color.purple.opacity(0.18), in: Capsule())
                            .foregroundStyle(.purple)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("View \(curatedCount) Steward-curated items")
                    }

                    Button {
                        store.curateInbox(force: true)
                    } label: {
                        if store.inboxCurating {
                            ProgressView()
                                .controlSize(.mini)
                                .tint(.purple)
                                .frame(width: 28, height: 28)
                        } else {
                            Image(systemName: "sparkles")
                                .font(.subheadline.weight(.semibold))
                                .frame(width: 30, height: 30)
                                .background(Color.white.opacity(0.07), in: Circle())
                                .foregroundStyle(.purple)
                        }
                    }
                    .buttonStyle(.plain)
                    .disabled(store.inboxCurating)
                    .accessibilityLabel("Run Inbox Steward curation")

                    GlobalPauseIconButton(store: store.globalPause)

                    Button {
                        store.showPushSettingsSheet = true
                    } label: {
                        let pushActive = PushNotificationManager.shared.isAuthorized
                            && (store.pushStatus?.preferences.enabled ?? true)
                        Image(systemName: pushActive ? "bell.badge.fill" : "bell.slash")
                            .font(.subheadline.weight(.semibold))
                            .frame(width: 30, height: 30)
                            .background(Color.white.opacity(0.07), in: Circle())
                            .foregroundStyle(pushActive ? Color.orange : Color.secondary)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Push notification settings")

                    Button {
                        store.refreshInbox()
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.subheadline.weight(.semibold))
                            .frame(width: 30, height: 30)
                            .background(Color.white.opacity(0.07), in: Circle())
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Refresh Execution Inbox")
                }
            }
            .padding(.horizontal, 14)

            ScrollView(.horizontal) {
                HStack(spacing: 6) {
                    ForEach(Self.categoryMeta, id: \.id) { cat in
                        let count = cat.id == "all"
                            ? allEntries.count
                            : allEntries.filter { $0.category == cat.id }.count
                        if cat.id == "all" || count > 0 || selectedCategory == cat.id {
                            let isSelected = selectedCategory == cat.id
                            Button {
                                selectedCategory = cat.id
                            } label: {
                                HStack(spacing: 4) {
                                    Text(cat.label)
                                        .font(.caption.weight(.semibold))
                                    if count > 0 {
                                        Text("\(count)")
                                            .font(.caption2.weight(.bold).monospacedDigit())
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background(
                                                isSelected ? Color.black.opacity(0.25) : Color.white.opacity(0.1),
                                                in: Capsule()
                                            )
                                    }
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(
                                    isSelected ? Color.orange : Color.white.opacity(0.07),
                                    in: Capsule()
                                )
                                .foregroundStyle(isSelected ? Color.black : Color.secondary)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .padding(.horizontal, 14)
            }
            .scrollIndicators(.hidden)
        }
        .padding(.top, 6)
        .padding(.bottom, 8)
        .background(Color(red: 0.055, green: 0.072, blue: 0.108).opacity(0.96))
        .overlay(alignment: .bottom) {
            Rectangle()
                .fill(Color.white.opacity(0.07))
                .frame(height: 1)
        }
    }
}

private struct InboxReelCardPage: View {
    let entry: MobileInboxEntry
    let index: Int
    let totalCount: Int
    let isBusy: Bool
    let discussTurnCount: Int
    let showSwipeCue: Bool
    let onAnswerQuestion: (String, [MobileQuestionAnswer]) -> Void
    let onDismissQuestion: (String, String?) -> Void
    let onReplyPending: (String) -> Void
    let onExecuteAction: (MobileInboxAction, String?) -> Void
    let onOpenDirectDiscuss: () -> Void
    let onOpenAsideDiscuss: () -> Void
    let onSnooze: () -> Void
    let onDismiss: () -> Void
    let onJumpPrev: (() -> Void)?
    let onJumpNext: (() -> Void)?

    @State private var showFullDetail = false
    @State private var showBundleMembers = false
    @State private var pendingDraftText = ""
    @State private var showReopenComposer = false
    @State private var reopenReasonText = ""

    private var severityColor: Color {
        switch entry.severity.lowercased() {
        case "critical": return .red
        case "high": return .orange
        case "normal": return .indigo
        default: return .cyan
        }
    }

    private var attentionColor: Color {
        guard let level = entry.operatorBrief?.attentionLevel.lowercased() else {
            return severityColor
        }
        switch level {
        case "decision_required": return .red
        case "review_recommended": return .orange
        case "informational": return .green
        default: return severityColor
        }
    }

    private var accentBorderColor: Color {
        if entry.category == "completed_awaiting_inspection", entry.operatorBrief != nil {
            return attentionColor
        }
        return severityColor
    }

    private var visibleActions: [MobileInboxAction] {
        entry.actions.filter { act in
            // Question cards & pending replies have dedicated inline controls; dismiss/snooze
            // live on the right-hand Reels thumb rail so actions stay clean & uncluttered.
            if entry.questionPrompt != nil && (act.kind == "answer_question" || act.kind == "dismiss_question") {
                return false
            }
            if entry.pendingReply != nil && (act.kind == "resolve_pending_reply" || act.kind == "open_chat_reply") {
                return false
            }
            if act.kind == "dismiss_inbox_entry" && act.style != "primary" {
                return false
            }
            // Technical Details are already rendered inline in the expandable DisclosureGroup.
            if act.kind == "inspect_work" && entry.operatorBrief?.technicalDetails != nil {
                return false
            }
            return act.kind != "focus_iso_node"
        }
    }

    var body: some View {
        ZStack {
            LinearGradient(
                colors: [
                    accentBorderColor.opacity(0.18),
                    Color(red: 0.04, green: 0.055, blue: 0.085),
                    Color(red: 0.03, green: 0.04, blue: 0.065),
                ],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )

            HStack(alignment: .bottom, spacing: 10) {
                ScrollView(.vertical) {
                    VStack(alignment: .leading, spacing: 12) {
                        headerMetaRow

                        Text(entry.operatorBrief?.headline ?? entry.title)
                            .font(.title3.weight(.bold))
                            .foregroundStyle(.primary)
                            .fixedSize(horizontal: false, vertical: true)

                        if let brief = entry.operatorBrief, entry.questionPrompt == nil {
                            OperatorBriefSectionView(brief: brief)
                        } else if !entry.summary.isEmpty && entry.questionPrompt == nil {
                            Text(entry.summary)
                                .font(.subheadline)
                                .foregroundStyle(.primary.opacity(0.88))
                                .fixedSize(horizontal: false, vertical: true)
                        }

                        if let note = entry.curationNote, !note.isEmpty {
                            HStack(alignment: .top, spacing: 6) {
                                Image(systemName: "sparkles")
                                    .font(.caption2)
                                    .foregroundStyle(.purple)
                                    .padding(.top, 2)
                                Text(note)
                                    .font(.caption)
                                    .foregroundStyle(.purple.opacity(0.95))
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(Color.purple.opacity(0.14), in: RoundedRectangle(cornerRadius: 10))
                        }

                        if !entry.bundleMembers.isEmpty {
                            bundleMembersSection
                        }

                        if let techText = technicalDetailsText, entry.questionPrompt == nil {
                            DisclosureGroup(
                                showFullDetail ? "Hide technical details" : "Technical details",
                                isExpanded: $showFullDetail
                            ) {
                                Text(techText)
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(.top, 4)
                            }
                            .font(.caption.weight(.semibold))
                            .tint(.secondary)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(Color.white.opacity(0.04), in: RoundedRectangle(cornerRadius: 10))
                        }

                        interactiveBody
                    }
                    .padding(16)
                    .background(
                        Color(red: 0.075, green: 0.095, blue: 0.14).opacity(0.92),
                        in: RoundedRectangle(cornerRadius: 20)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 20)
                            .stroke(accentBorderColor.opacity(0.35), lineWidth: 1.2)
                    )
                }
                .scrollIndicators(.hidden)
                .scrollBounceBehavior(.basedOnSize)

                rightThumbRail
            }
            .padding(.horizontal, 12)
            .padding(.top, 12)
            .padding(.bottom, showSwipeCue ? 34 : 14)

            if showSwipeCue {
                VStack {
                    Spacer()
                    HStack(spacing: 5) {
                        Image(systemName: "chevron.up")
                            .font(.caption2.weight(.bold))
                        Text("Swipe up for next (\(totalCount - 1) more)")
                            .font(.caption2.weight(.semibold))
                    }
                    .foregroundStyle(.secondary)
                    .padding(.bottom, 8)
                }
                .allowsHitTesting(false)
            }
        }
    }

    private var technicalDetailsText: String? {
        if let td = entry.operatorBrief?.technicalDetails?.trimmingCharacters(in: .whitespacesAndNewlines),
           !td.isEmpty {
            return td
        }
        if let d = entry.detail?.trimmingCharacters(in: .whitespacesAndNewlines), !d.isEmpty {
            return d
        }
        return nil
    }

    private var headerMetaRow: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                if let brief = entry.operatorBrief {
                    HStack(spacing: 4) {
                        Circle()
                            .fill(attentionColor)
                            .frame(width: 6, height: 6)
                        Text(brief.attentionLabel)
                            .font(.caption2.weight(.heavy))
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(attentionColor.opacity(0.22), in: Capsule())
                    .foregroundStyle(attentionColor)
                } else {
                    Text(entry.severity.uppercased())
                        .font(.caption2.weight(.heavy))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(severityColor.opacity(0.24), in: Capsule())
                        .foregroundStyle(severityColor)
                }

                Text(entry.categoryLabel)
                    .font(.caption2.weight(.bold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(Color.white.opacity(0.1), in: Capsule())
                    .foregroundStyle(.primary)

                if entry.bundledCount > 0 {
                    Text("Bundle · \(entry.bundledCount)")
                        .font(.caption2.weight(.bold))
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(Color.purple.opacity(0.2), in: Capsule())
                        .foregroundStyle(.purple)
                }
                if entry.supersededCount > 0 {
                    Text("Merged +\(entry.supersededCount)")
                        .font(.caption2.weight(.bold))
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(Color.purple.opacity(0.2), in: Capsule())
                        .foregroundStyle(.purple)
                }

                Spacer(minLength: 4)

                Text(relativeAgeText)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            if let pid = entry.projectId, !pid.isEmpty {
                HStack(spacing: 5) {
                    Image(systemName: "folder.fill")
                        .font(.caption2)
                        .foregroundStyle(.orange)
                    Text(pid)
                        .font(.caption.weight(.semibold).monospaced())
                        .foregroundStyle(.orange)
                    if let wid = entry.workItemId, !wid.isEmpty {
                        Text("· \(wid)")
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
    }

    private var bundleMembersSection: some View {
        DisclosureGroup(
            "Included items (\(entry.bundleMembers.count))",
            isExpanded: $showBundleMembers
        ) {
            VStack(alignment: .leading, spacing: 6) {
                ForEach(entry.bundleMembers, id: \.id) { member in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(member.title)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.primary)
                        if !member.summary.isEmpty {
                            Text(member.summary)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                    }
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color.white.opacity(0.04), in: RoundedRectangle(cornerRadius: 8))
                }
            }
            .padding(.top, 4)
        }
        .font(.caption.weight(.semibold))
        .tint(.purple)
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(Color.purple.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
    }

    @ViewBuilder
    private var interactiveBody: some View {
        if let prompt = entry.questionPrompt {
            QuestionPromptCardView(
                prompt: prompt,
                onAnswer: onAnswerQuestion,
                onDismiss: onDismissQuestion,
                onDiscussDirect: { _ in onOpenDirectDiscuss() },
                onDiscussAside: { _ in onOpenAsideDiscuss() }
            )
        } else if let pr = entry.pendingReply {
            pendingReplyBody(pr)
        } else {
            genericActionsBody
        }
    }

    private func pendingReplyBody(_ pr: MobilePendingReply) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            if !pr.choices.isEmpty {
                VStack(spacing: 8) {
                    ForEach(pr.choices, id: \.self) { choice in
                        let isFirst = choice == pr.choices.first
                        Button {
                            onReplyPending(choice)
                        } label: {
                            Text(choice)
                                .font(.subheadline.weight(.semibold))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 10)
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(isFirst ? Color.orange : Color.white.opacity(0.14))
                        .disabled(isBusy)
                    }
                }
            }

            HStack(spacing: 8) {
                TextField(
                    pr.choices.isEmpty ? "Type your reply…" : "Or type custom answer…",
                    text: $pendingDraftText
                )
                .font(.subheadline)
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .background(Color.black.opacity(0.32), in: RoundedRectangle(cornerRadius: 12))
                .overlay(
                    RoundedRectangle(cornerRadius: 12)
                        .stroke(Color.white.opacity(0.14), lineWidth: 1)
                )
                .onSubmit {
                    submitPendingDraft()
                }

                Button("Send") {
                    submitPendingDraft()
                }
                .buttonStyle(.borderedProminent)
                .tint(.orange)
                .disabled(isBusy || pendingDraftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }

    private var genericActionsBody: some View {
        VStack(alignment: .leading, spacing: 10) {
            if showReopenComposer {
                VStack(alignment: .leading, spacing: 6) {
                    TextField("Why reopen this work item?", text: $reopenReasonText)
                        .font(.subheadline)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .background(Color.black.opacity(0.35), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(Color.orange.opacity(0.4), lineWidth: 1)
                        )
                    HStack(spacing: 8) {
                        Button("Confirm Reopen") {
                            if let reopenAct = entry.actions.first(where: { $0.kind == "reopen_work" }) {
                                let reason = reopenReasonText.trimmingCharacters(in: .whitespacesAndNewlines)
                                showReopenComposer = false
                                reopenReasonText = ""
                                onExecuteAction(reopenAct, reason.isEmpty ? nil : reason)
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                        .controlSize(.small)

                        Button("Cancel") {
                            showReopenComposer = false
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }
            }

            if !visibleActions.isEmpty {
                VStack(spacing: 8) {
                    ForEach(visibleActions, id: \.self) { act in
                        Button {
                            if act.kind == "reopen_work" {
                                showReopenComposer.toggle()
                            } else {
                                onExecuteAction(act, nil)
                            }
                        } label: {
                            HStack {
                                if isBusy {
                                    ProgressView().controlSize(.mini)
                                }
                                Text(act.label)
                                    .font(.subheadline.weight(.semibold))
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 6)
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(actionTint(for: act.style))
                        .disabled(isBusy)
                    }
                }
            }

            HStack(spacing: 8) {
                Button {
                    onOpenDirectDiscuss()
                } label: {
                    Label("Discuss with \(entry.discussTargetLabel)", systemImage: "text.bubble.fill")
                        .font(.caption.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 4)
                }
                .buttonStyle(.bordered)
                .tint(.orange)
            }
        }
    }

    private var rightThumbRail: some View {
        VStack(spacing: 14) {
            if let onJumpPrev {
                Button(action: onJumpPrev) {
                    Image(systemName: "chevron.up")
                        .font(.caption.weight(.bold))
                        .frame(width: 36, height: 36)
                        .background(Color.white.opacity(0.08), in: Circle())
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Previous inbox item")
            }

            ReelRailButton(
                icon: "text.bubble.fill",
                label: discussTurnCount > 0 ? "Discuss (\(discussTurnCount))" : "Discuss",
                tint: .orange,
                disabled: isBusy,
                action: onOpenDirectDiscuss
            )

            ReelRailButton(
                icon: "sparkles.rectangle.stack.fill",
                label: "Aside",
                tint: .cyan,
                disabled: isBusy,
                action: onOpenAsideDiscuss
            )

            ReelRailButton(
                icon: "clock.arrow.circlepath",
                label: "Snooze",
                tint: .yellow,
                disabled: isBusy,
                action: onSnooze
            )

            ReelRailButton(
                icon: "xmark.circle.fill",
                label: "Dismiss",
                tint: .secondary,
                disabled: isBusy,
                action: onDismiss
            )

            if let onJumpNext {
                Button(action: onJumpNext) {
                    Image(systemName: "chevron.down")
                        .font(.caption.weight(.bold))
                        .frame(width: 36, height: 36)
                        .background(Color.white.opacity(0.08), in: Circle())
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Next inbox item")
            }
        }
        .frame(width: 54)
        .padding(.bottom, 6)
    }

    private func submitPendingDraft() {
        let trimmed = pendingDraftText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        pendingDraftText = ""
        onReplyPending(trimmed)
    }

    private func actionTint(for style: String) -> Color {
        switch style {
        case "primary": return .orange
        case "danger": return .red
        default: return Color(red: 0.22, green: 0.27, blue: 0.36)
        }
    }

    private var relativeAgeText: String {
        let created = Date(timeIntervalSince1970: TimeInterval(entry.createdAtEpochMs) / 1000.0)
        let secs = max(0, Int(Date().timeIntervalSince(created)))
        if secs < 60 { return "just now" }
        if secs < 3600 { return "\(secs / 60)m ago" }
        if secs < 86400 { return "\(secs / 3600)h ago" }
        return "\(secs / 86400)d ago"
    }
}

private struct ReelRailButton: View {
    let icon: String
    let label: String
    let tint: Color
    let disabled: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 4) {
                Image(systemName: icon)
                    .font(.title3.weight(.semibold))
                    .frame(width: 44, height: 44)
                    .background(tint.opacity(0.18), in: Circle())
                    .overlay(
                        Circle()
                            .stroke(tint.opacity(0.4), lineWidth: 1)
                    )
                    .foregroundStyle(tint)
                Text(label)
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.primary.opacity(0.88))
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
            }
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.5 : 1.0)
    }
}

private struct InboxZeroReelsView: View {
    let isFiltered: Bool
    let totalAllCount: Int
    let addressedCount: Int
    let curatedCount: Int
    let onShowAll: () -> Void
    let onRefresh: () -> Void
    let onOpenCurated: () -> Void

    var body: some View {
        VStack(spacing: 14) {
            Spacer()
            Image(systemName: "checkmark.seal.fill")
                .font(.system(size: 54))
                .foregroundStyle(.green)
                .accessibilityHidden(true)

            Text(isFiltered ? "Category Clear" : "Inbox Zero")
                .font(.title2.weight(.bold))

            Text(
                addressedCount > 0
                    ? "You addressed \(addressedCount) item\(addressedCount == 1 ? "" : "s") this session."
                    : isFiltered
                        ? "No remaining items in this category."
                        : "Nothing across your cluster needs your attention right now."
            )
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .multilineTextAlignment(.center)
            .padding(.horizontal, 28)

            HStack(spacing: 10) {
                if isFiltered && totalAllCount > 0 {
                    Button("Show All (\(totalAllCount))", action: onShowAll)
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                }
                Button("Refresh", action: onRefresh)
                    .buttonStyle(.bordered)
                if curatedCount > 0 {
                    Button("Curated (\(curatedCount))", action: onOpenCurated)
                        .buttonStyle(.bordered)
                        .tint(.purple)
                }
            }
            Spacer()
        }
        .frame(maxWidth: .infinity)
    }
}

private struct StewardCuratedSheetView: View {
    let entries: [MobileInboxCuratedEntry]
    let stewardStatus: MobileInboxStewardStatus?
    let onRestore: (String) -> Void

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                if let st = stewardStatus, let summary = st.lastSummary, !summary.isEmpty {
                    Section("Inbox Steward") {
                        Text(summary)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }

                Section("Hidden / Merged by Steward (\(entries.count))") {
                    if entries.isEmpty {
                        Text("No Steward-curated entries right now.")
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(entries, id: \.entryId) { rec in
                            VStack(alignment: .leading, spacing: 6) {
                                HStack {
                                    Text(rec.decisionKind.replacingOccurrences(of: "_", with: " ").uppercased())
                                        .font(.caption2.weight(.bold))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(Color.purple.opacity(0.2), in: Capsule())
                                        .foregroundStyle(.purple)
                                    Spacer()
                                    Button("Restore") {
                                        onRestore(rec.entryId)
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.mini)
                                    .tint(.orange)
                                }
                                Text(rec.title)
                                    .font(.subheadline.weight(.semibold))
                                Text(rec.reason)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            .padding(.vertical, 2)
                        }
                    }
                }
            }
            .navigationTitle("Steward Curated")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}

/// Executive plain-English summary section for operator-friendly Inbox Reels cards.
/// Extracted as its own invalidation boundary per SwiftUI composition best practices.
private struct OperatorBriefSectionView: View {
    let brief: MobileInboxOperatorBrief

    private var attentionTint: Color {
        switch brief.attentionLevel.lowercased() {
        case "decision_required": return .red
        case "review_recommended": return .orange
        default: return .green
        }
    }

    private var attentionIcon: String {
        switch brief.attentionLevel.lowercased() {
        case "decision_required": return "exclamationmark.octagon.fill"
        case "review_recommended": return "exclamationmark.triangle.fill"
        default: return "checkmark.seal.fill"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !brief.whatWasDone.isEmpty {
                briefTextSection(title: "What was done?", body: brief.whatWasDone)
            }

            if !brief.whyItMatters.isEmpty {
                briefTextSection(title: "Why does it matter?", body: brief.whyItMatters)
            }

            if !brief.results.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text("RESULTS")
                        .font(.caption2.weight(.heavy))
                        .foregroundStyle(.secondary)
                    ForEach(brief.results, id: \.self) { item in
                        HStack(alignment: .top, spacing: 6) {
                            Image(systemName: "checkmark.circle.fill")
                                .font(.caption)
                                .foregroundStyle(.green)
                                .padding(.top, 2)
                            Text(item)
                                .font(.footnote)
                                .foregroundStyle(.primary.opacity(0.92))
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
            }

            if !brief.risks.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text("RISKS & CAVEATS")
                        .font(.caption2.weight(.heavy))
                        .foregroundStyle(.orange)
                    ForEach(brief.risks, id: \.self) { risk in
                        HStack(alignment: .top, spacing: 6) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .font(.caption)
                                .foregroundStyle(.orange)
                                .padding(.top, 2)
                            Text(risk)
                                .font(.footnote)
                                .foregroundStyle(.orange.opacity(0.95))
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
            }

            if !brief.attentionReason.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text("REQUIRES YOUR ATTENTION?")
                        .font(.caption2.weight(.heavy))
                        .foregroundStyle(.secondary)
                    HStack(alignment: .top, spacing: 7) {
                        Image(systemName: attentionIcon)
                            .font(.footnote)
                            .foregroundStyle(attentionTint)
                            .padding(.top, 1)
                        Text(brief.attentionReason)
                            .font(.footnote.weight(.medium))
                            .foregroundStyle(.primary.opacity(0.94))
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(attentionTint.opacity(0.13), in: RoundedRectangle(cornerRadius: 10))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10)
                            .stroke(attentionTint.opacity(0.32), lineWidth: 1)
                    )
                }
            }

            if let next = brief.whatsNext, !next.isEmpty {
                briefTextSection(title: "What's next?", body: next)
            }
        }
    }

    private func briefTextSection(title: String, body: String) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(title.uppercased())
                .font(.caption2.weight(.heavy))
                .foregroundStyle(.secondary)
            Text(body)
                .font(.subheadline)
                .foregroundStyle(.primary.opacity(0.92))
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}
