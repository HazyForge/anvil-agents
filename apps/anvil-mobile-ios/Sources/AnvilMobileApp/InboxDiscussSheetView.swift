import SwiftUI

/// Slide-up Discuss sheet opened directly from any Inbox Reel card or Chat Question Card.
/// Preserves BOTH discussion workflows without closing the open card or losing scroll position:
/// - **Direct**: talks directly to the owning agent (e.g. Quota Strategist, Project PM, System Ops)
///   via `RouteInterAgentMessage` before you submit an answer or action.
/// - **Aside Advisor**: omniscient read-only advisor inspecting live cluster state, git, and source
///   files, persisted cross-device in `daemon.db`.
struct InboxDiscussSheetView: View {
    let store: ChatStore
    let context: InboxDiscussContext

    @Environment(\.dismiss) private var dismiss
    @State private var mode: InboxDiscussMode
    @State private var inputText: String = ""
    @FocusState private var composerFocused: Bool

    private let bottomAnchorID = "inbox-discuss-bottom"

    init(store: ChatStore, context: InboxDiscussContext) {
        self.store = store
        self.context = context
        _mode = State(initialValue: context.initialMode)
    }

    private var directTurns: [InboxDiscussTurn] {
        store.discussTurnsByEntry[context.entryId] ?? []
    }

    private var activeAsideTurns: [MobileChatAsideTurn] {
        store.activeAsideThread?.turns ?? []
    }

    private var isBusy: Bool {
        mode == .direct ? store.discussBusy : store.asideBusy
    }

    private var activeError: String? {
        mode == .direct ? store.discussError : store.asideError
    }

    private var canSend: Bool {
        !isBusy && !inputText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var directStarters: [String] {
        var list = ["Why are you recommending this?"]
        if context.targetEntityId == "quota_strategist" {
            list.append("How does temporary revert work?")
            list.append("What if I unlock it, keep code on xhigh, and let other stuff flex?")
        } else if context.anchorKind == "conflict" {
            list.append("Which side is safer to keep, and what changed?")
        } else {
            list.append("What are the exact trade-offs of each option?")
            list.append("What happens immediately after I approve or answer?")
        }
        return list
    }

    private var asideStarters: [String] {
        switch context.anchorKind {
        case "question":
            return [
                "What is this actually asking and why?",
                "Check live quotas & code — is this recommendation right?",
                "What happens if I dismiss vs answer this?",
            ]
        case "conflict":
            return [
                "Inspect the git state — is source or destination safer?",
                "Which files differ and why did this conflict happen?",
            ]
        default:
            return [
                "Inspect live cluster state & code to verify this card",
                "Is it safe to approve/resolve this right now?",
                "What's the lowest-risk next step here?",
            ]
        }
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                Picker("Discuss Mode", selection: $mode) {
                    Text("Direct · \(context.targetLabel)")
                        .tag(InboxDiscussMode.direct)
                    Text("Aside Advisor (Read-Only)")
                        .tag(InboxDiscussMode.aside)
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Color(red: 0.06, green: 0.08, blue: 0.12))

                DiscussContextHeader(context: context, mode: mode)

                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 10) {
                            if mode == .direct {
                                directTranscriptSection
                            } else {
                                asideTranscriptSection
                            }

                            if isBusy {
                                HStack(spacing: 8) {
                                    ProgressView()
                                        .controlSize(.small)
                                        .tint(mode == .direct ? Color.orange : Color.cyan)
                                    Text(
                                        mode == .direct
                                            ? "Asking \(context.targetLabel)…"
                                            : "Inspecting live cluster state & codebase…"
                                    )
                                    .font(.caption)
                                    .foregroundStyle(mode == .direct ? Color.orange : Color.cyan)
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 8)
                                .background(
                                    (mode == .direct ? Color.orange : Color.cyan).opacity(0.1),
                                    in: RoundedRectangle(cornerRadius: 12)
                                )
                            }

                            if let err = activeError, !err.isEmpty {
                                Text(err)
                                    .font(.caption)
                                    .foregroundStyle(.red)
                                    .padding(10)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .background(Color.red.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
                            }

                            Color.clear
                                .frame(height: 1)
                                .id(bottomAnchorID)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                    }
                    .scrollDismissesKeyboard(.interactively)
                    .onChange(of: directTurns.count) { _, _ in
                        withAnimation(.easeOut(duration: 0.18)) {
                            proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                        }
                    }
                    .onChange(of: activeAsideTurns.count) { _, _ in
                        withAnimation(.easeOut(duration: 0.18)) {
                            proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                        }
                    }
                    .onChange(of: isBusy) { _, _ in
                        withAnimation(.easeOut(duration: 0.18)) {
                            proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                        }
                    }
                }

                HStack(alignment: .bottom, spacing: 8) {
                    TextField(
                        mode == .direct
                            ? "Ask \(context.targetLabel) about this card…"
                            : "Ask Aside Advisor (read-only)…",
                        text: $inputText,
                        axis: .vertical
                    )
                    .lineLimit(1...4)
                    .focused($composerFocused)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(
                        Color(red: 0.04, green: 0.055, blue: 0.08),
                        in: RoundedRectangle(cornerRadius: 20)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 20)
                            .stroke((mode == .direct ? Color.orange : Color.cyan).opacity(0.32), lineWidth: 1)
                    )

                    Button {
                        sendCurrentInput()
                    } label: {
                        Image(systemName: "arrow.up.circle.fill")
                            .font(.system(size: 32))
                            .foregroundStyle(
                                canSend
                                    ? (mode == .direct ? Color.orange : Color.cyan)
                                    : Color.gray.opacity(0.45)
                            )
                    }
                    .disabled(!canSend)
                    .accessibilityLabel("Send discussion message")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Color(red: 0.08, green: 0.1, blue: 0.145))
            }
            .background(Color(red: 0.04, green: 0.055, blue: 0.08))
            .navigationTitle("Discuss Card")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Text("Card stays open")
                        .font(.caption2.weight(.bold))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(
                            (mode == .direct ? Color.orange : Color.cyan).opacity(0.18),
                            in: Capsule()
                        )
                        .foregroundStyle(mode == .direct ? Color.orange : Color.cyan)
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") {
                        dismiss()
                    }
                    .fontWeight(.semibold)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
    }

    @ViewBuilder
    private var directTranscriptSection: some View {
        if directTurns.isEmpty && !store.discussBusy {
            DiscussStartersBox(
                intro: "Ask \(context.targetLabel) directly before answering or acting. The card stays open in Reels until you submit.",
                accent: .orange,
                starters: directStarters,
                onPick: { prompt in
                    store.sendDirectDiscussMessage(prompt, context: context)
                }
            )
        } else {
            ForEach(directTurns) { turn in
                DiscussTurnCard(
                    isUser: turn.isUser,
                    author: turn.author,
                    content: turn.text,
                    accent: .orange,
                    inspectedSources: []
                )
            }
        }
    }

    @ViewBuilder
    private var asideTranscriptSection: some View {
        if activeAsideTurns.isEmpty && !store.asideBusy {
            DiscussStartersBox(
                intro: "Get an independent read-only second opinion from Aside Advisor using live cluster state, quotas, git, and source files.",
                accent: .cyan,
                starters: asideStarters,
                onPick: { prompt in
                    store.sendAsideMessage(prompt)
                }
            )
        } else {
            ForEach(activeAsideTurns, id: \.turnId) { turn in
                DiscussTurnCard(
                    isUser: turn.role == "user",
                    author: turn.role == "user" ? "You" : "Aside Advisor",
                    content: turn.content,
                    accent: .cyan,
                    inspectedSources: turn.inspectedSources
                )
            }
        }
    }

    private func sendCurrentInput() {
        let outgoing = inputText
        inputText = ""
        if mode == .direct {
            store.sendDirectDiscussMessage(outgoing, context: context)
        } else {
            store.sendAsideMessage(outgoing)
        }
    }
}

private struct DiscussContextHeader: View {
    let context: InboxDiscussContext
    let mode: InboxDiscussMode

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text(mode == .direct ? context.targetLabel.uppercased() : "ASIDE · READ-ONLY")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(mode == .direct ? Color.orange : Color.cyan)
                if let pid = context.projectId, !pid.isEmpty {
                    Text("· \(pid)")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            Text(context.title)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.primary)
                .lineLimit(2)
            if !context.summary.isEmpty {
                Text(context.summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background((mode == .direct ? Color.orange : Color.cyan).opacity(0.09))
    }
}

private struct DiscussStartersBox: View {
    let intro: String
    let accent: Color
    let starters: [String]
    let onPick: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(intro)
                .font(.footnote)
                .foregroundStyle(.secondary)

            VStack(alignment: .leading, spacing: 7) {
                ForEach(starters, id: \.self) { prompt in
                    Button {
                        onPick(prompt)
                    } label: {
                        HStack {
                            Text(prompt)
                                .font(.footnote.weight(.medium))
                                .foregroundStyle(.primary)
                                .multilineTextAlignment(.leading)
                            Spacer(minLength: 6)
                            Image(systemName: "arrow.up.right")
                                .font(.caption2)
                                .foregroundStyle(accent)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 9)
                        .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(accent.opacity(0.28), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(.vertical, 6)
    }
}

private struct DiscussTurnCard: View {
    let isUser: Bool
    let author: String
    let content: String
    let accent: Color
    let inspectedSources: [String]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(author)
                .font(.caption2.weight(.bold))
                .foregroundStyle(isUser ? Color.blue : accent)

            if let attributed = try? AttributedString(
                markdown: content,
                options: AttributedString.MarkdownParsingOptions(
                    interpretedSyntax: .inlineOnlyPreservingWhitespace
                )
            ) {
                Text(attributed)
                    .font(.subheadline)
                    .foregroundStyle(.primary)
                    .textSelection(.enabled)
            } else {
                Text(content)
                    .font(.subheadline)
                    .foregroundStyle(.primary)
                    .textSelection(.enabled)
            }

            if !isUser && !inspectedSources.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 5) {
                        Text("Checked:")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.secondary)
                        ForEach(inspectedSources, id: \.self) { src in
                            Text(src)
                                .font(.caption2.monospaced())
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(accent.opacity(0.14), in: Capsule())
                                .foregroundStyle(accent)
                        }
                    }
                }
                .scrollIndicators(.hidden)
            }
        }
        .padding(11)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            isUser
                ? Color(red: 0.11, green: 0.21, blue: 0.42).opacity(0.55)
                : Color(red: 0.08, green: 0.11, blue: 0.17),
            in: RoundedRectangle(cornerRadius: 12)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(
                    isUser ? Color.blue.opacity(0.32) : accent.opacity(0.24),
                    lineWidth: 1
                )
        )
    }
}
