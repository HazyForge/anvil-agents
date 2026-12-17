import SwiftUI

/// Slide-up iOS sheet hosting an omniscient, strictly read-only Aside conversation with
/// `aside_advisor` right inside chat — never fires Categorizer, mutates work stacks, or
/// resolves open Question Cards.
struct ChatAsideSheetView: View {
    let store: ChatStore

    @Environment(\.dismiss) private var dismiss
    @State private var inputText: String = ""
    @FocusState private var composerFocused: Bool

    private let bottomAnchorID = "aside-bottom-anchor"

    private var activeThread: MobileChatAsideThread? {
        store.activeAsideThread
    }

    private var effectiveAnchor: MobileChatAsideAnchor {
        activeThread?.anchor ?? store.asideAnchor
    }

    private var turns: [MobileChatAsideTurn] {
        activeThread?.turns ?? []
    }

    private var starterQuestions: [String] {
        switch effectiveAnchor.kind {
        case "question":
            return [
                "What is this actually asking and why?",
                "Check live quotas & code — is this recommendation right?",
                "What happens if I unlock it with an xhigh coding floor?",
            ]
        case "conflict":
            return [
                "Inspect the git state — is source or destination safer?",
                "Which files differ and why did this conflict happen?",
            ]
        default:
            return [
                "Explain what's happening here from live state & code",
                "Check live quotas, active runs, and any inbox blockers",
                "What's the cleanest reply to send in main chat?",
            ]
        }
    }

    private var canSend: Bool {
        !store.asideBusy && !inputText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if !store.asideThreads.isEmpty {
                    AsideThreadSwitcherBar(
                        threads: store.asideThreads,
                        activeThreadId: store.activeAsideThreadId,
                        onSelect: { store.selectAsideThread($0) },
                        onStartNew: { store.startNewAsideThread() }
                    )
                }

                if effectiveAnchor.kind != "chat" {
                    AsideAnchorBanner(anchor: effectiveAnchor)
                }

                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 10) {
                            if turns.isEmpty && !store.asideBusy {
                                AsideEmptyStartersView(
                                    starters: starterQuestions,
                                    onPick: { prompt in
                                        store.sendAsideMessage(prompt)
                                    }
                                )
                            } else {
                                ForEach(turns, id: \.turnId) { turn in
                                    AsideTurnBubble(
                                        turn: turn,
                                        onUseInMainChat: {
                                            store.useAsideReplyInMainChat(turn.content)
                                        }
                                    )
                                    .id(turn.turnId)
                                }
                            }

                            if store.asideBusy {
                                HStack(spacing: 8) {
                                    ProgressView()
                                        .controlSize(.small)
                                        .tint(.cyan)
                                    Text("Inspecting live cluster state & codebase…")
                                        .font(.caption)
                                        .foregroundStyle(.cyan)
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 8)
                                .background(Color.cyan.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
                            }

                            if let err = store.asideError, !err.isEmpty {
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
                    .onChange(of: turns.count) { _, _ in
                        withAnimation(.easeOut(duration: 0.18)) {
                            proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                        }
                    }
                    .onChange(of: store.asideBusy) { _, _ in
                        withAnimation(.easeOut(duration: 0.18)) {
                            proxy.scrollTo(bottomAnchorID, anchor: .bottom)
                        }
                    }
                }

                HStack(alignment: .bottom, spacing: 8) {
                    TextField("Ask Aside Advisor (read-only)…", text: $inputText, axis: .vertical)
                        .lineLimit(1...4)
                        .focused($composerFocused)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 9)
                        .background(Color(red: 0.04, green: 0.055, blue: 0.08), in: RoundedRectangle(cornerRadius: 20))
                        .overlay(
                            RoundedRectangle(cornerRadius: 20)
                                .stroke(Color.cyan.opacity(0.28), lineWidth: 1)
                        )

                    Button {
                        let outgoing = inputText
                        inputText = ""
                        store.sendAsideMessage(outgoing)
                    } label: {
                        Image(systemName: "arrow.up.circle.fill")
                            .font(.system(size: 32))
                            .foregroundStyle(canSend ? .cyan : .gray.opacity(0.45))
                    }
                    .disabled(!canSend)
                    .accessibilityLabel("Send Aside message")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Color(red: 0.08, green: 0.1, blue: 0.145))
            }
            .background(Color(red: 0.04, green: 0.055, blue: 0.08))
            .navigationTitle("Chat Aside")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Text("Read-only")
                        .font(.caption2.weight(.bold))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.cyan.opacity(0.18), in: Capsule())
                        .foregroundStyle(.cyan)
                }
                ToolbarItemGroup(placement: .topBarTrailing) {
                    if activeThread != nil {
                        Button(role: .destructive) {
                            store.clearActiveAsideThread()
                        } label: {
                            Image(systemName: "trash")
                        }
                        .accessibilityLabel("Clear this Aside thread")
                    }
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
}

private struct AsideThreadSwitcherBar: View {
    let threads: [MobileChatAsideThread]
    let activeThreadId: String?
    let onSelect: (String?) -> Void
    let onStartNew: () -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                Button {
                    onStartNew()
                } label: {
                    Label("New", systemImage: "plus")
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(
                            activeThreadId == nil ? Color.cyan.opacity(0.22) : Color.white.opacity(0.06),
                            in: Capsule()
                        )
                        .foregroundStyle(activeThreadId == nil ? .cyan : .secondary)
                }
                .buttonStyle(.plain)

                ForEach(threads, id: \.threadId) { thread in
                    let isSelected = thread.threadId == activeThreadId
                    let label = thread.anchor.title ?? thread.anchor.projectId ?? "General Aside"
                    Button {
                        onSelect(thread.threadId)
                    } label: {
                        Text("\(label) (\(thread.turns.count))")
                            .font(.caption.weight(.medium))
                            .lineLimit(1)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(
                                isSelected ? Color.cyan.opacity(0.22) : Color.white.opacity(0.06),
                                in: Capsule()
                            )
                            .overlay(
                                Capsule()
                                    .stroke(isSelected ? Color.cyan.opacity(0.6) : Color.white.opacity(0.1), lineWidth: 1)
                            )
                            .foregroundStyle(isSelected ? .cyan : .secondary)
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
        }
        .background(Color(red: 0.06, green: 0.08, blue: 0.12))
    }
}

private struct AsideAnchorBanner: View {
    let anchor: MobileChatAsideAnchor

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text(anchor.kind.uppercased())
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(.cyan)
                if let pid = anchor.projectId, !pid.isEmpty {
                    Text("· \(pid)")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.secondary)
                }
                if let title = anchor.title, !title.isEmpty {
                    Text("· \(title)")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            if let excerpt = anchor.excerpt, !excerpt.isEmpty {
                Text(excerpt)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Color.cyan.opacity(0.09))
    }
}

private struct AsideEmptyStartersView: View {
    let starters: [String]
    let onPick: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Discuss anything from chat, open cards, quotas, or Anvil's codebase. The Aside Advisor reads live cluster state, git, and source files strictly read-only without touching main chat.")
                .font(.footnote)
                .foregroundStyle(.secondary)

            VStack(alignment: .leading, spacing: 6) {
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
                                .foregroundStyle(.cyan)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 9)
                        .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(Color.cyan.opacity(0.25), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(.vertical, 6)
    }
}

private struct AsideTurnBubble: View {
    let turn: MobileChatAsideTurn
    let onUseInMainChat: () -> Void

    private var isUser: Bool {
        turn.role == "user"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(isUser ? "You" : "Aside Advisor")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(isUser ? .blue : .cyan)
                if let model = turn.model, !model.isEmpty {
                    Text(model)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                if let ms = turn.durationMs, ms > 0 {
                    Text(String(format: "%.1fs", Double(ms) / 1000.0))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }

            if let attributed = try? AttributedString(
                markdown: turn.content,
                options: AttributedString.MarkdownParsingOptions(
                    interpretedSyntax: .inlineOnlyPreservingWhitespace
                )
            ) {
                Text(attributed)
                    .font(.subheadline)
                    .foregroundStyle(.primary)
                    .textSelection(.enabled)
            } else {
                Text(turn.content)
                    .font(.subheadline)
                    .foregroundStyle(.primary)
                    .textSelection(.enabled)
            }

            if !isUser && !turn.inspectedSources.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 5) {
                        Text("Checked:")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.secondary)
                        ForEach(turn.inspectedSources, id: \.self) { src in
                            Text(src)
                                .font(.caption2.monospaced())
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Color.cyan.opacity(0.14), in: Capsule())
                                .foregroundStyle(.cyan)
                        }
                    }
                }
            }

            if !isUser {
                Button {
                    onUseInMainChat()
                } label: {
                    Label("Use in Main Chat", systemImage: "arrow.uturn.left")
                        .font(.caption.weight(.semibold))
                }
                .buttonStyle(.bordered)
                .tint(.cyan)
                .controlSize(.mini)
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
                    isUser ? Color.blue.opacity(0.32) : Color.cyan.opacity(0.22),
                    lineWidth: 1
                )
        )
    }
}
