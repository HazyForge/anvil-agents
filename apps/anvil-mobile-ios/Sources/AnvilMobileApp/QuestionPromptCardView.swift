import SwiftUI

struct QuestionPromptCardView: View {
    let prompt: MobileQuestionPrompt
    let onAnswer: (String, [MobileQuestionAnswer]) -> Void
    let onDismiss: (String, String?) -> Void
    var onDiscussDirect: ((MobileQuestionPrompt) -> Void)? = nil
    var onDiscussAside: ((MobileQuestionPrompt) -> Void)? = nil

    @State private var selections: [String: [String]] = [:]
    @State private var otherActive: [String: Bool] = [:]
    @State private var otherText: [String: String] = [:]
    @State private var submitting = false

    private var isPending: Bool {
        prompt.status == "pending"
    }

    private var isBuilderSource: Bool {
        prompt.source == "builder_harness"
    }

    private var accentColor: Color {
        switch prompt.status {
        case "answered", "answered_by_pm":
            return .green
        case "dismissed", "expired":
            return .secondary
        default:
            return isBuilderSource ? .orange : .indigo
        }
    }

    private var statusBadgeText: String {
        switch prompt.status {
        case "pending":
            return "Needs answer"
        case "answered":
            return "✓ Answered"
        case "answered_by_pm":
            return "✓ Answered by PM"
        case "dismissed":
            return "Dismissed"
        case "expired":
            return "Expired"
        default:
            return prompt.status.capitalized
        }
    }

    private var sourceHeaderLabel: String {
        if isBuilderSource {
            let h = (prompt.harness ?? "Builder").uppercased()
            if let pid = prompt.projectId, !pid.isEmpty {
                return "\(h) · \(pid)"
            }
            return h
        }
        if let pid = prompt.projectId, !pid.isEmpty {
            return "Anvil · \(pid)"
        }
        return "Anvil Question"
    }

    private var answersById: [String: MobileQuestionAnswer] {
        var map: [String: MobileQuestionAnswer] = [:]
        for ans in prompt.answers {
            map[ans.questionId] = ans
        }
        return map
    }

    private var specDecisionText: String? {
        prompt.answers.first?.selected.first
    }

    private var canSubmit: Bool {
        guard isPending, !submitting, !prompt.questions.isEmpty else { return false }
        for q in prompt.questions {
            let selected = selections[q.id] ?? []
            let trimmedOther = (otherText[q.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let useOther = q.options.isEmpty || (otherActive[q.id] ?? false) || !trimmedOther.isEmpty
            if selected.isEmpty && !(useOther && !trimmedOther.isEmpty) {
                return false
            }
        }
        return true
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Circle()
                    .fill(accentColor)
                    .frame(width: 7, height: 7)
                    .accessibilityHidden(true)

                Text(sourceHeaderLabel)
                    .font(.caption.weight(.bold))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)

                Spacer(minLength: 6)

                Text(statusBadgeText)
                    .font(.caption2.weight(.bold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(accentColor.opacity(0.18), in: Capsule())
                    .foregroundStyle(accentColor)
            }

            if let change = prompt.productSpecChange {
                ProductSpecChangeCardView(change: change, isPending: isPending)
                if !isPending, let decision = specDecisionText {
                    Text(decision)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                }
            } else {
                Text(prompt.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.primary)

                if let summary = prompt.summary, !summary.isEmpty {
                    Text(summary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                VStack(alignment: .leading, spacing: 12) {
                    ForEach(prompt.questions, id: \.id) { q in
                        questionSection(for: q)
                    }
                }
            }

            if isPending {
                VStack(spacing: 6) {
                    // Product Spec cards carry their own Approve / Edit / Keep baseline actions.
                    if prompt.productSpecChange == nil {
                        HStack(spacing: 8) {
                            Button {
                                submitAnswers()
                            } label: {
                                Text(
                                    submitting
                                        ? "Submitting…"
                                        : (isBuilderSource ? "Send to Builder" : "Submit Answer")
                                )
                                .font(.caption.weight(.semibold))
                                .frame(maxWidth: .infinity)
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(isBuilderSource ? Color.orange : Color.indigo)
                            .controlSize(.small)
                            .disabled(!canSubmit)

                            Button("Dismiss") {
                                submitting = true
                                onDismiss(prompt.promptId, "Dismissed from iOS")
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            .disabled(submitting)
                        }
                    }

                    if onDiscussDirect != nil || onDiscussAside != nil {
                        HStack(spacing: 8) {
                            if let onDiscussDirect {
                                Button {
                                    onDiscussDirect(prompt)
                                } label: {
                                    Label("Discuss", systemImage: "text.bubble.fill")
                                        .font(.caption.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                }
                                .buttonStyle(.bordered)
                                .tint(.orange)
                                .controlSize(.small)
                            }

                            if let onDiscussAside {
                                Button {
                                    onDiscussAside(prompt)
                                } label: {
                                    Label("Aside", systemImage: "bubble.left.and.text.bubble.right")
                                        .font(.caption.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                }
                                .buttonStyle(.bordered)
                                .tint(.cyan)
                                .controlSize(.small)
                            }
                        }
                    }
                }
            } else if let resolvedBy = prompt.resolvedBy, !resolvedBy.isEmpty {
                HStack {
                    Text("Resolved by \(resolvedBy)")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 4)
                    if let onDiscussAside {
                        Button("Aside") {
                            onDiscussAside(prompt)
                        }
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.cyan)
                    }
                }
            }
        }
        .padding(11)
        .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(accentColor.opacity(0.4), lineWidth: 1)
        )
        .onChange(of: prompt.status) { _, newStatus in
            if newStatus != "pending" {
                submitting = false
            }
        }
    }

    @ViewBuilder
    private func questionSection(for q: MobileStructuredQuestion) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                if let header = q.header, !header.isEmpty {
                    Text(header.uppercased())
                        .font(.caption2.weight(.bold))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 4))
                        .foregroundStyle(.secondary)
                }
                Text(q.question)
                    .font(.footnote.weight(.medium))
                    .foregroundStyle(.primary)
            }

            if isPending {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(q.options, id: \.label) { opt in
                        optionRow(question: q, option: opt)
                    }

                    if q.allowOther || q.options.isEmpty {
                        otherInputSection(for: q)
                    }
                }
            } else {
                resolvedSummary(for: q)
            }
        }
    }

    private func optionRow(question q: MobileStructuredQuestion, option opt: MobileQuestionOption) -> some View {
        let isSelected = (selections[q.id] ?? []).contains(opt.label)
        return Button {
            toggleOption(question: q, label: opt.label)
        } label: {
            HStack(alignment: .top, spacing: 8) {
                Image(
                    systemName: q.multiSelect
                        ? (isSelected ? "checkmark.square.fill" : "square")
                        : (isSelected ? "largecircle.fill.circle" : "circle")
                )
                .foregroundStyle(isSelected ? accentColor : .secondary)
                .font(.subheadline)
                .padding(.top, 1)

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(opt.label)
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.primary)
                            .multilineTextAlignment(.leading)

                        if opt.recommended {
                            Text("Recommended")
                                .font(.caption2.weight(.bold))
                                .padding(.horizontal, 6)
                                .padding(.vertical, 1)
                                .background(Color.green.opacity(0.2), in: Capsule())
                                .foregroundStyle(.green)
                        }
                    }

                    if let desc = opt.description, !desc.isEmpty {
                        Text(desc)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.leading)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 9)
            .padding(.vertical, 8)
            .background(
                isSelected ? accentColor.opacity(0.14) : Color.white.opacity(0.04),
                in: RoundedRectangle(cornerRadius: 9)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 9)
                    .stroke(isSelected ? accentColor : Color.white.opacity(0.12), lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
        .disabled(submitting)
    }

    @ViewBuilder
    private func otherInputSection(for q: MobileStructuredQuestion) -> some View {
        let isOtherOn = q.options.isEmpty || (otherActive[q.id] ?? false)
        VStack(alignment: .leading, spacing: 6) {
            if !q.options.isEmpty {
                Button {
                    toggleOther(for: q)
                } label: {
                    HStack(spacing: 8) {
                        Image(
                            systemName: q.multiSelect
                                ? (isOtherOn ? "checkmark.square.fill" : "square")
                                : (isOtherOn ? "largecircle.fill.circle" : "circle")
                        )
                        .foregroundStyle(isOtherOn ? accentColor : .secondary)
                        .font(.subheadline)

                        Text("Other (custom answer)")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.primary)

                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 9)
                    .padding(.vertical, 8)
                    .background(
                        isOtherOn ? accentColor.opacity(0.14) : Color.white.opacity(0.04),
                        in: RoundedRectangle(cornerRadius: 9)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 9)
                            .stroke(isOtherOn ? accentColor : Color.white.opacity(0.12), lineWidth: 1)
                    )
                }
                .buttonStyle(.plain)
                .disabled(submitting)
            }

            if isOtherOn {
                let binding = Binding<String>(
                    get: { otherText[q.id] ?? "" },
                    set: { newValue in
                        otherText[q.id] = newValue
                        if !q.multiSelect && !newValue.isEmpty {
                            selections[q.id] = []
                            otherActive[q.id] = true
                        }
                    }
                )
                Group {
                    if q.isSecret {
                        SecureField("Enter secret value…", text: binding)
                    } else {
                        TextField(
                            q.options.isEmpty ? "Type your answer…" : "Type custom answer…",
                            text: binding
                        )
                    }
                }
                .font(.footnote)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color.black.opacity(0.3), in: RoundedRectangle(cornerRadius: 8))
                .overlay(
                    RoundedRectangle(cornerRadius: 8)
                        .stroke(Color.white.opacity(0.15), lineWidth: 1)
                )
                .disabled(submitting)
            }
        }
    }

    @ViewBuilder
    private func resolvedSummary(for q: MobileStructuredQuestion) -> some View {
        let ans = answersById[q.id]
        let values: [String] = {
            guard let ans else { return [] }
            var out = ans.selected
            if let other = ans.otherText, !other.isEmpty {
                out.append(other)
            }
            return out
        }()

        if prompt.status == "dismissed" || prompt.status == "expired" || values.isEmpty {
            Text(prompt.status == "dismissed" ? "Dismissed" : "Resolved")
                .font(.caption)
                .foregroundStyle(.secondary)
                .italic()
        } else {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(values, id: \.self) { val in
                        Text(q.isSecret ? "••••••" : val)
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .background(Color.green.opacity(0.16), in: RoundedRectangle(cornerRadius: 7))
                            .foregroundStyle(.green)
                    }
                }
            }
        }
    }

    private func toggleOption(question q: MobileStructuredQuestion, label: String) {
        var cur = selections[q.id] ?? []
        if q.multiSelect {
            if let idx = cur.firstIndex(of: label) {
                cur.remove(at: idx)
            } else {
                cur.append(label)
            }
            selections[q.id] = cur
        } else {
            selections[q.id] = [label]
            otherActive[q.id] = false
        }
    }

    private func toggleOther(for q: MobileStructuredQuestion) {
        if q.multiSelect {
            otherActive[q.id] = !(otherActive[q.id] ?? false)
        } else {
            selections[q.id] = []
            otherActive[q.id] = true
        }
    }

    private func submitAnswers() {
        submitting = true
        let answers: [MobileQuestionAnswer] = prompt.questions.map { q in
            let selected = selections[q.id] ?? []
            let trimmed = (otherText[q.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let useOther = q.options.isEmpty || (otherActive[q.id] ?? false) || !trimmed.isEmpty
            return MobileQuestionAnswer(
                questionId: q.id,
                selected: selected,
                otherText: (useOther && !trimmed.isEmpty) ? trimmed : nil
            )
        }
        onAnswer(prompt.promptId, answers)
    }
}
