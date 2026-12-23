import SwiftUI

// MARK: - Change card (Chat, Inbox Reels, and the Product Spec section)

/// One per-change / per-conflict Product Spec proposal with its three decisions.
struct ProductSpecChangeCardView: View {
    let change: MobileProductSpecChange
    var isPending: Bool = true
    var showsProject: Bool = false

    @Environment(ProductSpecStore.self) private var store
    @State private var showEditSheet = false
    @State private var showRejectPrompt = false
    @State private var rejectNote = ""

    private var isConflict: Bool { change.changeKind == "conflict" }
    private var isInitial: Bool { change.changeKind == "initial_spec" }
    private var isBusy: Bool { store.resolvingPromptIds.contains(change.promptId) }
    private var rejectLabel: String { isInitial ? "Reject" : "Keep baseline" }

    private var kindLabel: String {
        if isConflict { return "Conflict" }
        return isInitial ? "New spec" : "Amendment"
    }

    private var kindTone: GuidelineReaderBadge.Tone {
        if isConflict { return .orange }
        return isInitial ? .green : .cyan
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                GuidelineBadgePill(label: kindLabel, tone: kindTone)
                Text(showsProject ? "\(change.projectId) · \(change.targetPath)" : change.targetPath)
                    .font(.caption2.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            VStack(alignment: .leading, spacing: 2) {
                Text(change.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.primary)
                Text(change.effectSummary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if let instruction = change.conflictingInstruction {
                VStack(alignment: .leading, spacing: 4) {
                    Label("Your instruction that conflicts", systemImage: "exclamationmark.triangle.fill")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.orange)
                    Text(instruction)
                        .font(.subheadline)
                        .foregroundStyle(.primary)
                        .textSelection(.enabled)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.orange.opacity(0.13), in: RoundedRectangle(cornerRadius: 10))
                .overlay(
                    RoundedRectangle(cornerRadius: 10)
                        .stroke(Color.orange.opacity(0.5), lineWidth: 1)
                )
            }

            if !change.rationale.isEmpty {
                Text(change.rationale)
                    .font(.footnote)
                    .foregroundStyle(.primary)
            }

            if let baseline = change.baselineExcerpt {
                ProductSpecExcerptView(title: "Current baseline", markdown: baseline)
            }
            ProductSpecExcerptView(
                title: change.mode == "append_section" ? "Text to add" : "Proposed",
                markdown: change.proposedMarkdown,
                isProposed: true
            )

            if let error = store.cardErrors[change.promptId] {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            if isPending {
                actions
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .sheet(isPresented: $showEditSheet) {
            ProductSpecCardEditSheet(change: change)
        }
        .alert(isInitial ? "Reject this draft?" : "Keep the current spec?", isPresented: $showRejectPrompt) {
            TextField("Note for the agent (optional)", text: $rejectNote)
            Button("Cancel", role: .cancel) {}
            Button(rejectLabel) {
                store.resolve(change, decision: .reject(note: rejectNote.isEmpty ? nil : rejectNote))
            }
        } message: {
            Text("The proposal is closed and nothing is written.")
        }
    }

    private var actions: some View {
        VStack(spacing: 8) {
            Button {
                store.resolve(change, decision: .approve)
            } label: {
                Group {
                    if isBusy {
                        ProgressView().controlSize(.small)
                    } else {
                        Text("Approve")
                    }
                }
                .font(.subheadline.weight(.semibold))
                .frame(maxWidth: .infinity, minHeight: 30)
            }
            .buttonStyle(.borderedProminent)
            .tint(isConflict ? Color.white.opacity(0.16) : Color.indigo)

            HStack(spacing: 8) {
                Button {
                    showEditSheet = true
                } label: {
                    Text("Edit & apply")
                        .font(.footnote.weight(.semibold))
                        .frame(maxWidth: .infinity, minHeight: 28)
                }
                Button {
                    showRejectPrompt = true
                } label: {
                    Text(rejectLabel)
                        .font(.footnote.weight(.semibold))
                        .frame(maxWidth: .infinity, minHeight: 28)
                }
            }
            .buttonStyle(.bordered)
            .tint(.primary)
        }
        .disabled(isBusy)
    }
}

/// Rendered Markdown excerpt that collapses when long so decisions stay within thumb reach.
private struct ProductSpecExcerptView: View {
    let title: String
    let markdown: String
    var isProposed: Bool = false

    @State private var isExpanded = false

    private var isLong: Bool {
        markdown.count > 420 || markdown.split(separator: "\n").count > 9
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)

            MarkdownContentView(content: markdown, baseFont: .footnote, compactSpacing: true)
                .padding(10)
                .frame(maxHeight: isLong && !isExpanded ? 170 : nil, alignment: .top)
                .clipped()
                .background(Color.black.opacity(0.26), in: RoundedRectangle(cornerRadius: 10))
                .overlay(
                    RoundedRectangle(cornerRadius: 10)
                        .stroke(
                            isProposed ? Color.indigo.opacity(0.6) : Color.white.opacity(0.12),
                            lineWidth: 1
                        )
                )

            if isLong {
                Button(isExpanded ? "Show less" : "Show all") {
                    isExpanded.toggle()
                }
                .font(.caption.weight(.semibold))
                .buttonStyle(.plain)
                .foregroundStyle(.orange)
                .frame(minHeight: 28)
            }
        }
    }
}

/// Markdown editor prefilled with a card's proposal.
private struct ProductSpecCardEditSheet: View {
    let change: MobileProductSpecChange

    @Environment(ProductSpecStore.self) private var store
    @Environment(\.dismiss) private var dismiss

    private var text: Binding<String> {
        Binding(
            get: { store.cardDrafts[change.promptId] ?? change.proposedMarkdown },
            set: { store.cardDrafts[change.promptId] = $0 }
        )
    }

    private var isEmpty: Bool {
        text.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 10) {
                Text(change.effectSummary)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                ProductSpecMarkdownEditor(text: text)
            }
            .padding(14)
            .background(GuidelineTheme.background)
            .navigationTitle(change.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Apply") {
                        store.resolve(change, decision: .editAndApprove(markdown: text.wrappedValue))
                        dismiss()
                    }
                    .disabled(isEmpty)
                }
                ToolbarItem(placement: .bottomBar) {
                    Button("Reset to proposal") {
                        store.cardDrafts[change.promptId] = nil
                    }
                    .disabled(text.wrappedValue == change.proposedMarkdown)
                }
            }
        }
    }
}

private struct ProductSpecMarkdownEditor: View {
    @Binding var text: String

    var body: some View {
        TextEditor(text: $text)
            .font(.system(.footnote, design: .monospaced))
            .textInputAutocapitalization(.sentences)
            .scrollContentBackground(.hidden)
            .padding(8)
            .frame(maxWidth: .infinity, minHeight: 200, maxHeight: .infinity)
            .background(Color.black.opacity(0.3), in: RoundedRectangle(cornerRadius: 10))
            .overlay(
                RoundedRectangle(cornerRadius: 10)
                    .stroke(Color.white.opacity(0.14), lineWidth: 1)
            )
            .accessibilityLabel("Markdown")
    }
}

// MARK: - Guidelines section: read, create, amend

struct GuidelineProductSpecSectionView: View {
    let guidelines: GuidelinesStore
    @Bindable var store: ProductSpecStore

    var body: some View {
        // A real container (not `Group`) so the editor sheet is attached exactly once.
        VStack(alignment: .leading, spacing: 12) {
            if guidelines.selectedProjectId == nil {
                projectPicker
            } else if let spec = store.spec {
                content(for: spec)
            } else if let error = store.loadError {
                GuidelineErrorCard(message: error) {
                    store.load(projectId: guidelines.selectedProjectId)
                }
            } else {
                GuidelineLoadingCard(message: "Loading the Product Spec…")
            }
        }
        .sheet(item: $store.editor) { _ in
            ProductSpecEditorSheet(store: store)
        }
    }

    @ViewBuilder
    private var projectPicker: some View {
        if guidelines.availableProjects.isEmpty {
            GuidelineEmptyCard(message: "No projects are registered on this daemon yet.")
        } else {
            GuidelineSectionHeader(title: "Choose a project")
            ForEach(guidelines.availableProjects) { project in
                Button {
                    guidelines.selectProject(project.id)
                } label: {
                    HStack {
                        Text(project.name)
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.primary)
                        Spacer()
                        Image(systemName: "chevron.right")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                    }
                    .padding(14)
                    .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 12))
                }
                .buttonStyle(.plain)
            }
        }
    }

    @ViewBuilder
    private func content(for spec: MobileProductSpec) -> some View {
        if let error = store.loadError {
            GuidelineErrorCard(message: error) {
                store.load(projectId: guidelines.selectedProjectId)
            }
        }
        if let notice = store.notice {
            GuidelineInfoBanner(
                icon: notice.isError ? "exclamationmark.triangle" : "checkmark.circle",
                text: notice.text,
                tone: notice.isError ? .red : .green
            )
        }

        if !spec.pendingChanges.isEmpty {
            GuidelineSectionHeader(title: "Waiting for your review (\(spec.pendingChanges.count))")
            ForEach(spec.pendingChanges, id: \.promptId) { change in
                ProductSpecChangeCardView(change: change)
                    .padding(12)
                    .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
                    .overlay(
                        RoundedRectangle(cornerRadius: 14)
                            .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
                    )
            }
        }

        if spec.exists {
            documentHeader(for: spec)
            ForEach(readableSections(of: spec), id: \.startLine) { section in
                ProductSpecSectionRow(section: section) {
                    store.beginEdit(section: section)
                }
            }
            Button {
                store.beginNewSection()
            } label: {
                Label("Add section", systemImage: "plus")
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity, minHeight: 32)
            }
            .buttonStyle(.bordered)
            .tint(.orange)
        } else {
            emptyState(for: spec)
        }
    }

    private func documentHeader(for spec: MobileProductSpec) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(spec.path)
                    .font(.footnote.monospaced())
                    .foregroundStyle(.primary)
                Text(
                    "\(spec.sourceKind == "kb_fallback" ? "Stored in the project knowledge base" : "Live from the repo") · \(spec.totalChars.formatted()) characters"
                )
                .font(.caption)
                .foregroundStyle(.secondary)
            }
            HStack(spacing: 8) {
                Button {
                    guidelines.openDocument(readerDocument(for: spec))
                } label: {
                    Text("Read full document")
                        .frame(maxWidth: .infinity, minHeight: 28)
                }
                Button {
                    store.beginEditDocument()
                } label: {
                    Text("Edit full document")
                        .frame(maxWidth: .infinity, minHeight: 28)
                }
            }
            .font(.footnote.weight(.semibold))
            .buttonStyle(.bordered)
            .tint(.primary)
        }
        .padding(.top, 4)
    }

    private func emptyState(for spec: MobileProductSpec) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("This project has no Product Spec")
                .font(.headline)
            Text("Agents read it to decide what they can settle on their own and what to ask you.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            if spec.starterTemplate != nil {
                Button {
                    store.beginCreate(fromTemplate: true)
                } label: {
                    Text("Start from template")
                        .font(.subheadline.weight(.semibold))
                        .frame(maxWidth: .infinity, minHeight: 32)
                }
                .buttonStyle(.borderedProminent)
                .tint(.orange)
            }
            Button {
                store.beginCreate(fromTemplate: false)
            } label: {
                Text("Start blank")
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity, minHeight: 32)
            }
            .buttonStyle(.bordered)
            .tint(.primary)
        }
        .padding(.vertical, 12)
    }

    /// Level-2 sections already contain their nested headings; fall back to deeper ones if absent.
    private func readableSections(of spec: MobileProductSpec) -> [MobileProductSpecSection] {
        let candidates = spec.sections.filter { $0.level >= 2 }
        guard let top = candidates.map(\.level).min() else { return [] }
        return candidates.filter { $0.level == top }
    }

    private func readerDocument(for spec: MobileProductSpec) -> GuidelineReaderDocument {
        GuidelineReaderDocument(
            id: "product-spec-\(spec.projectId)",
            title: "Product Spec",
            subtitle: "",
            badges: [GuidelineReaderBadge(label: spec.path, tone: .cyan, isMonospaced: true)],
            content: spec.content,
            alternateContent: nil,
            primaryToggleLabel: "Formatted",
            alternateToggleLabel: "Raw",
            isLoading: false,
            errorMessage: nil,
            retrySkillName: nil,
            retrySkillSource: nil
        )
    }
}

private struct ProductSpecSectionRow: View {
    let section: MobileProductSpecSection
    let onEdit: () -> Void

    @State private var isExpanded = false

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            VStack(alignment: .leading, spacing: 12) {
                if section.body.isEmpty {
                    Text("This section is empty.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    MarkdownContentView(content: section.body, baseFont: .subheadline)
                }
                Button("Edit section", action: onEdit)
                    .font(.footnote.weight(.semibold))
                    .buttonStyle(.bordered)
                    .tint(.orange)
            }
            .padding(.top, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            Text(section.title)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.primary)
                .multilineTextAlignment(.leading)
        }
        .tint(.secondary)
        .padding(12)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 12))
    }
}

// MARK: - Editor sheet

private struct ProductSpecEditorSheet: View {
    @Bindable var store: ProductSpecStore

    @State private var showPreview = false
    @State private var confirmDiscard = false

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if let draft = store.editor {
                        fields(for: draft)
                    }
                }
                .padding(14)
            }
            .scrollDismissesKeyboard(.interactively)
            .background(GuidelineTheme.background)
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        if store.editor?.isDirty == true {
                            confirmDiscard = true
                        } else {
                            store.closeEditor()
                        }
                    }
                    .disabled(store.isEditorBusy)
                }
                ToolbarItem(placement: .primaryAction) {
                    Button(showPreview ? "Edit" : "Preview") {
                        showPreview.toggle()
                    }
                    .disabled(store.editor?.hasText != true)
                }
            }
            .confirmationDialog(
                "Discard your changes?",
                isPresented: $confirmDiscard,
                titleVisibility: .visible
            ) {
                Button("Discard", role: .destructive) { store.closeEditor() }
                Button("Keep editing", role: .cancel) {}
            }
        }
        .interactiveDismissDisabled(store.editor?.isDirty == true || store.isEditorBusy)
    }

    private var title: String {
        guard let draft = store.editor else { return "Product Spec" }
        switch draft.kind {
        case .document(let baseline):
            return baseline.isEmpty ? "Create Product Spec" : "Edit full document"
        case .section(let section):
            return section.title
        case .newSection:
            return "Add section"
        }
    }

    private var textBinding: Binding<String> {
        Binding(get: { store.editor?.text ?? "" }, set: { store.editor?.text = $0 })
    }

    private var headingBinding: Binding<String> {
        Binding(get: { store.editor?.heading ?? "" }, set: { store.editor?.heading = $0 })
    }

    private var rationaleBinding: Binding<String> {
        Binding(get: { store.editor?.rationale ?? "" }, set: { store.editor?.rationale = $0 })
    }

    @ViewBuilder
    private func fields(for draft: ProductSpecEditorDraft) -> some View {
        if case .section = draft.kind {
            Picker(
                "How to change this section",
                selection: Binding(
                    get: { draft.sectionMode },
                    set: { store.editor?.selectMode($0) }
                )
            ) {
                ForEach(ProductSpecEditorDraft.SectionMode.allCases) { mode in
                    Text(mode.label).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            .disabled(draft.isTextDirty || store.isEditorBusy)
        }

        if case .newSection = draft.kind {
            labeledField("Section title", text: headingBinding)
        }

        if showPreview && draft.hasText {
            MarkdownContentView(content: draft.text, baseFont: .subheadline)
        } else {
            ProductSpecMarkdownEditor(text: textBinding)
                .frame(height: 340)
                .disabled(store.isEditorBusy)
        }

        labeledField("Reason (shown on the review card)", text: rationaleBinding)

        if let drift = store.drift {
            VStack(alignment: .leading, spacing: 8) {
                Text(drift.message)
                    .font(.footnote)
                    .foregroundStyle(.orange)
                if drift.canOverwrite {
                    Button("Overwrite with my version") {
                        store.save(overwrite: true)
                    }
                    .font(.footnote.weight(.semibold))
                    .buttonStyle(.bordered)
                    .tint(.orange)
                }
            }
        }
        if let error = store.editorError {
            Text(error)
                .font(.footnote)
                .foregroundStyle(.red)
        }
        if !draft.canStage {
            Text("Another heading shares this title, so it can only be saved directly.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }

        VStack(spacing: 8) {
            Button {
                store.save()
            } label: {
                Text(store.isSaving ? "Saving…" : saveLabel(for: draft))
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity, minHeight: 32)
            }
            .buttonStyle(.borderedProminent)
            .tint(.orange)
            .disabled(!draft.isReady || store.isEditorBusy)

            Button {
                store.sendForReview()
            } label: {
                Text(store.isStaging ? "Sending…" : "Send for review")
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity, minHeight: 32)
            }
            .buttonStyle(.bordered)
            .tint(.primary)
            .disabled(!draft.isReady || !draft.canStage || store.isEditorBusy)
        }
    }

    private func saveLabel(for draft: ProductSpecEditorDraft) -> String {
        if case .document(let baseline) = draft.kind, baseline.isEmpty {
            return "Create spec"
        }
        return "Save to spec"
    }

    private func labeledField(_ label: String, text: Binding<String>) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            TextField(label, text: text, prompt: Text(""))
                .font(.subheadline)
                .padding(10)
                .background(Color.black.opacity(0.3), in: RoundedRectangle(cornerRadius: 10))
                .overlay(
                    RoundedRectangle(cornerRadius: 10)
                        .stroke(Color.white.opacity(0.14), lineWidth: 1)
                )
                .disabled(store.isEditorBusy)
        }
    }
}
