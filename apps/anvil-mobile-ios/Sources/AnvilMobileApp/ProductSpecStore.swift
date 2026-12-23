import Foundation
import Observation

/// One in-progress operator edit, carrying the baseline it was opened from so the Rust core can
/// detect drift before writing.
struct ProductSpecEditorDraft: Identifiable, Equatable, Sendable {
    enum Kind: Equatable, Sendable {
        case document(baseline: String)
        case section(MobileProductSpecSection)
        case newSection
    }

    enum SectionMode: String, CaseIterable, Identifiable, Sendable {
        case rewrite
        case add

        var id: String { rawValue }

        var label: String {
            switch self {
            case .rewrite: return "Rewrite"
            case .add: return "Add to end"
            }
        }
    }

    let id: String
    let projectId: String
    let kind: Kind
    let initialText: String
    var text: String
    var heading: String = ""
    var rationale: String = ""
    var sectionMode: SectionMode = .rewrite

    init(projectId: String, kind: Kind, text: String) {
        self.id = UUID().uuidString
        self.projectId = projectId
        self.kind = kind
        self.initialText = text
        self.text = text
    }

    var hasText: Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// Whether the text differs from what the current mode started with.
    var isTextDirty: Bool {
        sectionMode == .add ? hasText : text != initialText
    }

    var isDirty: Bool {
        isTextDirty || !heading.isEmpty || !rationale.isEmpty
    }

    var isReady: Bool {
        guard hasText else { return false }
        if case .newSection = kind {
            return !heading.trimmingCharacters(in: CharacterSet(charactersIn: "# \n\t")).isEmpty
        }
        return true
    }

    /// Whether a review card can target this edit without ambiguity.
    var canStage: Bool {
        if case .section(let section) = kind {
            return section.canStage
        }
        return true
    }

    var edit: MobileProductSpecEdit {
        switch kind {
        case .document(let baseline):
            return .document(baseline: baseline, text: text)
        case .section(let section):
            return sectionMode == .rewrite
                ? .replaceSection(section: section, text: text)
                : .appendToSection(section: section, text: text)
        case .newSection:
            return .newSection(heading: heading, text: text)
        }
    }

    mutating func selectMode(_ mode: SectionMode) {
        guard mode != sectionMode, !isTextDirty else { return }
        sectionMode = mode
        text = mode == .rewrite ? initialText : ""
    }
}

struct ProductSpecDrift: Equatable, Sendable {
    let message: String
    let canOverwrite: Bool
}

struct ProductSpecNotice: Equatable, Sendable {
    let text: String
    let isError: Bool
}

/// `@Observable` adapter over the Product Spec UniFFI bindings, shared by the Guidelines tab, the
/// Inbox Reels, and Chat so resolving a card anywhere updates every surface.
///
/// Reading needs the `view` scope and sending for review needs `execute`; saving and resolving
/// cards need `admin`, which the daemon enforces.
@Observable
@MainActor
final class ProductSpecStore {
    private(set) var projectId: String? = nil
    private(set) var spec: MobileProductSpec? = nil
    private(set) var isLoading: Bool = false
    private(set) var loadError: String? = nil
    var notice: ProductSpecNotice? = nil

    // Editor sheet
    var editor: ProductSpecEditorDraft? = nil
    private(set) var isSaving: Bool = false
    private(set) var isStaging: Bool = false
    private(set) var editorError: String? = nil
    private(set) var drift: ProductSpecDrift? = nil

    // Per-card resolution state, keyed by prompt so sibling cards never affect each other
    private(set) var resolvingPromptIds: Set<String> = []
    private(set) var cardErrors: [String: String] = [:]
    var cardDrafts: [String: String] = [:]

    /// Reports `(message, applied)` after a card is resolved from any surface.
    @ObservationIgnored var onCardResolved: ((String, Bool) -> Void)? = nil
    @ObservationIgnored private let core: AnvilMobileClient
    @ObservationIgnored private var loadGen: UInt64 = 0
    @ObservationIgnored private var sessionGen: UInt64 = 0

    init(core: AnvilMobileClient) {
        self.core = core
    }

    var isEditorBusy: Bool { isSaving || isStaging }

    func reset() {
        loadGen &+= 1
        sessionGen &+= 1
        projectId = nil
        spec = nil
        isLoading = false
        loadError = nil
        notice = nil
        editor = nil
        isSaving = false
        isStaging = false
        editorError = nil
        drift = nil
        resolvingPromptIds = []
        cardErrors = [:]
        cardDrafts = [:]
    }

    // MARK: - Reading

    /// Re-read the spec, keeping the current copy on screen while the same project refreshes.
    func load(projectId target: String?) {
        loadGen &+= 1
        let gen = loadGen
        if projectId != target {
            projectId = target
            spec = nil
            notice = nil
        }
        loadError = nil
        guard let target else {
            isLoading = false
            return
        }
        isLoading = true
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let fetched = try coreRef.getProductSpec(projectId: target)
                await MainActor.run {
                    guard self.loadGen == gen else { return }
                    self.spec = fetched
                    self.isLoading = false
                }
            } catch {
                await MainActor.run {
                    guard self.loadGen == gen else { return }
                    self.loadError = Self.describe(error)
                    self.isLoading = false
                }
            }
        }
    }

    /// Adopt a mutation response; it supersedes any read still in flight.
    private func adopt(_ next: MobileProductSpec) {
        guard next.projectId == projectId else { return }
        loadGen &+= 1
        isLoading = false
        loadError = nil
        var merged = next
        if merged.starterTemplate == nil {
            merged.starterTemplate = spec?.starterTemplate
        }
        spec = merged
    }

    // MARK: - Editing

    func beginCreate(fromTemplate: Bool) {
        guard let projectId, let spec else { return }
        open(
            ProductSpecEditorDraft(
                projectId: projectId,
                kind: .document(baseline: ""),
                text: fromTemplate ? (spec.starterTemplate ?? "") : ""
            )
        )
    }

    func beginEditDocument() {
        guard let projectId, let spec else { return }
        open(
            ProductSpecEditorDraft(
                projectId: projectId,
                kind: .document(baseline: spec.content),
                text: spec.content
            )
        )
    }

    func beginEdit(section: MobileProductSpecSection) {
        guard let projectId else { return }
        open(ProductSpecEditorDraft(projectId: projectId, kind: .section(section), text: section.body))
    }

    func beginNewSection() {
        guard let projectId else { return }
        open(ProductSpecEditorDraft(projectId: projectId, kind: .newSection, text: ""))
    }

    private func open(_ draft: ProductSpecEditorDraft) {
        notice = nil
        editorError = nil
        drift = nil
        editor = draft
    }

    func closeEditor() {
        editor = nil
        editorError = nil
        drift = nil
    }

    func save(overwrite: Bool = false) {
        guard let draft = editor, draft.isReady, !isEditorBusy else { return }
        isSaving = true
        editorError = nil
        drift = nil
        let session = sessionGen
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let outcome = try coreRef.saveProductSpecEdit(
                    projectId: draft.projectId,
                    edit: draft.edit,
                    overwrite: overwrite
                )
                await MainActor.run {
                    guard self.sessionGen == session else { return }
                    self.isSaving = false
                    switch outcome {
                    case .saved(let saved):
                        self.adopt(saved)
                        self.closeEditor()
                        self.notice = ProductSpecNotice(
                            text: saved.sourceKind == "kb_fallback"
                                ? "Saved to the project knowledge base. No local repo is bound."
                                : "Saved to \(saved.path).",
                            isError: false
                        )
                    case .drifted(let message, let canOverwrite, let latest):
                        self.adopt(latest)
                        self.drift = ProductSpecDrift(message: message, canOverwrite: canOverwrite)
                    }
                }
            } catch {
                await MainActor.run {
                    guard self.sessionGen == session else { return }
                    self.isSaving = false
                    self.editorError = Self.describe(error)
                }
            }
        }
    }

    func sendForReview() {
        guard let draft = editor, draft.isReady, draft.canStage, !isEditorBusy else { return }
        isStaging = true
        editorError = nil
        drift = nil
        let session = sessionGen
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let result = try coreRef.stageProductSpecEdit(
                    projectId: draft.projectId,
                    edit: draft.edit,
                    rationale: draft.rationale.isEmpty ? nil : draft.rationale
                )
                await MainActor.run {
                    guard self.sessionGen == session else { return }
                    self.isStaging = false
                    if var current = self.spec, current.projectId == draft.projectId {
                        current.pendingChanges = result.pendingChanges
                        self.adopt(current)
                    }
                    self.closeEditor()
                    self.notice = ProductSpecNotice(
                        text: result.mergedIntoExisting
                            ? "Updated the matching card that was already waiting for review."
                            : "Sent to the Inbox. The spec stays as it is until the card is approved.",
                        isError: false
                    )
                }
            } catch {
                await MainActor.run {
                    guard self.sessionGen == session else { return }
                    self.isStaging = false
                    self.editorError = Self.describe(error)
                }
            }
        }
    }

    // MARK: - Resolving cards

    func resolve(_ change: MobileProductSpecChange, decision: MobileProductSpecDecision) {
        let promptId = change.promptId
        guard !resolvingPromptIds.contains(promptId) else { return }
        resolvingPromptIds.insert(promptId)
        cardErrors[promptId] = nil
        let session = sessionGen
        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let result = try coreRef.resolveProductSpecChange(
                    projectId: change.projectId,
                    promptId: promptId,
                    decision: decision
                )
                await MainActor.run {
                    guard self.sessionGen == session else { return }
                    self.resolvingPromptIds.remove(promptId)
                    self.cardDrafts[promptId] = nil
                    let message = result.applied
                        ? "Applied to \(change.targetPath)."
                        : "Kept the current Product Spec."
                    if result.spec.projectId == self.projectId {
                        self.notice = ProductSpecNotice(text: message, isError: false)
                    }
                    self.adopt(result.spec)
                    self.onCardResolved?(message, result.applied)
                }
            } catch {
                await MainActor.run {
                    guard self.sessionGen == session else { return }
                    self.resolvingPromptIds.remove(promptId)
                    self.cardErrors[promptId] = Self.describe(error)
                }
            }
        }
    }

    private static func describe(_ error: Error) -> String {
        guard let err = error as? MobileClientError else {
            return error.localizedDescription
        }
        switch err {
        case .Unauthorized(let message):
            guard message.contains("admin") else { return message }
            return "This iPhone is not allowed to change the Product Spec. Grant it the admin scope from Studio → Devices & Sessions, then try again."
        case .InvalidInput(let message),
             .Network(let message),
             .Protocol(let message):
            return message
        }
    }
}
