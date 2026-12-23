import Foundation
import Observation

// MARK: - Guidelines Navigation & Filter Types

enum GuidelineSection: String, CaseIterable, Identifiable, Hashable, Sendable {
    case contexts
    case productSpec = "product_spec"
    case prompts
    case composition
    case skills
    case policies

    var id: String { rawValue }

    var title: String {
        switch self {
        case .productSpec: return "Product Spec"
        case .contexts: return "Contexts"
        case .prompts: return "Prompts"
        case .composition: return "Composition"
        case .skills: return "Skills"
        case .policies: return "Policies"
        }
    }

    var systemImage: String {
        switch self {
        case .productSpec: return "doc.badge.gearshape"
        case .contexts: return "shield.lefthalf.filled"
        case .prompts: return "text.quote"
        case .composition: return "square.stack.3d.up"
        case .skills: return "wand.and.stars"
        case .policies: return "slider.horizontal.3"
        }
    }
}

enum GuidelineContextFilter: String, CaseIterable, Identifiable, Hashable, Sendable {
    case all
    case guardrail
    case law
    case guidance
    case capability
    case builtin
    case playbooks
    case templates

    var id: String { rawValue }

    var label: String {
        switch self {
        case .all: return "All"
        case .guardrail: return "Guardrails"
        case .law: return "Laws"
        case .guidance: return "Guidance"
        case .capability: return "Capabilities"
        case .builtin: return "Built-in"
        case .playbooks: return "Playbooks"
        case .templates: return "Templates"
        }
    }
}

enum GuidelineCompositionMode: String, CaseIterable, Identifiable, Hashable, Sendable {
    case preview
    case transparency

    var id: String { rawValue }

    var label: String {
        switch self {
        case .preview: return "Composed Preview"
        case .transparency: return "Token Breakdown"
        }
    }
}

enum GuidelineCompositionTarget: String, CaseIterable, Identifiable, Hashable, Sendable {
    case builders
    case projectManager = "project_manager"
    case systemOps = "system_ops"
    case specialists
    case humanTrier = "human_trier"
    case artifactProducer = "artifact_producer"
    case masterDriver = "master_driver"
    case inboxSteward = "inbox_steward"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .builders: return "Builders"
        case .projectManager: return "Project Mgr"
        case .systemOps: return "System Ops"
        case .specialists: return "Specialists"
        case .humanTrier: return "Human Trier"
        case .artifactProducer: return "Artifact Prod"
        case .masterDriver: return "Master Driver"
        case .inboxSteward: return "Inbox Steward"
        }
    }

    /// Role string expected by `InspectContextComposition`.
    var inspectRole: String {
        switch self {
        case .builders: return "builder"
        case .specialists: return "specialist"
        default: return rawValue
        }
    }

    var supportsHarnessSelection: Bool {
        self == .builders || self == .masterDriver
    }
}

enum GuidelineCompositionHarness: String, CaseIterable, Identifiable, Hashable, Sendable {
    case codex
    case claude
    case pi
    case agy
    case master

    var id: String { rawValue }

    var label: String {
        switch self {
        case .codex: return "Codex"
        case .claude: return "Claude"
        case .pi: return "Pi"
        case .agy: return "Agy"
        case .master: return "Master"
        }
    }
}

struct GuidelineProjectOption: Identifiable, Equatable, Hashable, Sendable {
    let id: String
    let name: String
}

struct GuidelineSkillSourceBucket: Identifiable, Equatable, Hashable, Sendable {
    let source: String
    let count: Int
    var id: String { source }
}

struct GuidelineReaderBadge: Identifiable, Equatable, Hashable, Sendable {
    enum Tone: Equatable, Hashable, Sendable {
        case neutral
        case red
        case orange
        case cyan
        case purple
        case green
        case yellow
    }

    let id: String
    let label: String
    let tone: Tone
    let isMonospaced: Bool

    init(
        id: String? = nil,
        label: String,
        tone: Tone = .neutral,
        isMonospaced: Bool = false
    ) {
        self.id = id ?? "\(label)-\(isMonospaced)"
        self.label = label
        self.tone = tone
        self.isMonospaced = isMonospaced
    }
}

struct GuidelineReaderDocument: Identifiable, Equatable, Sendable {
    let id: String
    var title: String
    var subtitle: String
    var badges: [GuidelineReaderBadge]
    var content: String
    var alternateContent: String?
    var primaryToggleLabel: String
    var alternateToggleLabel: String
    var isLoading: Bool
    var errorMessage: String?
    var retrySkillName: String?
    var retrySkillSource: String?
}

// MARK: - Guidelines Store (Backed by `anvil-mobile-core` UniFFI `/v1/rpc` Read Bindings)

/// Dedicated `@Observable` store for the native iOS Guidelines tab so Guideline browsing,
/// search filtering, and `SKILL.md` reads never invalidate Chat or Inbox Reels subtrees.
///
/// Strictly enforces read-only posture (`AuthScope::View`) matching paired iOS device tokens
/// (`[View, Execute]`); mutating context/prompt edits remain gated behind `AuthScope::Admin`.
@Observable
@MainActor
final class GuidelinesStore {
    var selectedSection: GuidelineSection = .contexts
    var selectedProjectId: String? = nil
    var availableProjects: [GuidelineProjectOption] = []

    // Contexts
    var contextsCatalog: MobileContextsCatalog? = nil
    var isLoadingContexts: Bool = false
    var contextsError: String? = nil
    var contextsSearch: String = ""
    var contextsFilter: GuidelineContextFilter = .all

    // System Prompts
    var promptsCatalog: MobileSystemPromptCatalog? = nil
    var isLoadingPrompts: Bool = false
    var promptsError: String? = nil
    var promptsSearch: String = ""
    var promptsCategoryFilter: String = "all"

    // Composition
    var compositionMode: GuidelineCompositionMode = .preview
    var compositionTarget: GuidelineCompositionTarget = .builders
    var compositionHarness: GuidelineCompositionHarness = .codex
    var composedPreview: MobileComposedContextsPreview? = nil
    var compositionReport: MobileContextCompositionReport? = nil
    var isLoadingComposition: Bool = false
    var compositionError: String? = nil

    // Skills
    var skills: [MobileAvailableSkill] = []
    var hasLoadedSkills: Bool = false
    var isLoadingSkills: Bool = false
    var skillsError: String? = nil
    var skillsSearch: String = ""
    var skillsSourceFilter: String = "all"

    // Policies
    var policies: MobileRuntimePolicies? = nil
    var isLoadingPolicies: Bool = false
    var policiesError: String? = nil

    // Document / SKILL.md Reader Sheet
    var activeDocument: GuidelineReaderDocument? = nil

    /// Paired iOS clients hold `[View, Execute]` scopes and consume strictly read-only
    /// `AuthScope::View` UniFFI guideline bindings; mutating edits require `AuthScope::Admin`.
    let isReadOnlyAccess: Bool = true

    /// Editable Product Spec state; the only Guidelines section that can write (admin scope).
    @ObservationIgnored let productSpec: ProductSpecStore
    @ObservationIgnored private let core: AnvilMobileClient
    @ObservationIgnored private var skillsProjectKey: String? = nil
    @ObservationIgnored private var policiesProjectKey: String? = nil
    @ObservationIgnored private var contextsGen: UInt64 = 0
    @ObservationIgnored private var promptsGen: UInt64 = 0
    @ObservationIgnored private var compositionGen: UInt64 = 0
    @ObservationIgnored private var skillsGen: UInt64 = 0
    @ObservationIgnored private var policiesGen: UInt64 = 0

    init(core: AnvilMobileClient) {
        self.core = core
        self.productSpec = ProductSpecStore(core: core)
    }

    func onTabOpened() {
        if availableProjects.isEmpty && policies == nil {
            loadPolicies(force: false)
        }
        loadActiveSection(force: false)
    }

    func onConnected(isTabActive: Bool = false) {
        if availableProjects.isEmpty && policies == nil {
            loadPolicies(force: false)
        }
        if isTabActive {
            loadActiveSection(force: activeSectionHasError)
        }
    }

    func onEndpointChanged(isTabActive: Bool) {
        contextsGen &+= 1
        promptsGen &+= 1
        compositionGen &+= 1
        skillsGen &+= 1
        policiesGen &+= 1

        selectedProjectId = nil
        availableProjects = []

        contextsCatalog = nil
        isLoadingContexts = false
        contextsError = nil

        promptsCatalog = nil
        isLoadingPrompts = false
        promptsError = nil

        composedPreview = nil
        compositionReport = nil
        isLoadingComposition = false
        compositionError = nil

        skills = []
        hasLoadedSkills = false
        skillsProjectKey = nil
        isLoadingSkills = false
        skillsError = nil
        skillsSourceFilter = "all"

        policies = nil
        policiesProjectKey = nil
        isLoadingPolicies = false
        policiesError = nil

        activeDocument = nil
        productSpec.reset()

        if isTabActive {
            onTabOpened()
        }
    }

    private var activeSectionHasError: Bool {
        switch selectedSection {
        case .productSpec: return productSpec.loadError != nil
        case .contexts: return contextsError != nil
        case .prompts: return promptsError != nil
        case .composition: return compositionError != nil
        case .skills: return skillsError != nil
        case .policies: return policiesError != nil
        }
    }

    var isActiveSectionLoading: Bool {
        switch selectedSection {
        case .productSpec: return productSpec.isLoading
        case .contexts: return isLoadingContexts
        case .prompts: return isLoadingPrompts
        case .composition: return isLoadingComposition
        case .skills: return isLoadingSkills
        case .policies: return isLoadingPolicies
        }
    }

    func selectSection(_ section: GuidelineSection) {
        selectedSection = section
        loadActiveSection(force: false)
    }

    func selectProject(_ projectId: String?) {
        guard selectedProjectId != projectId else { return }
        selectedProjectId = projectId
        switch selectedSection {
        case .productSpec:
            productSpec.load(projectId: projectId)
        case .composition:
            loadComposition(force: true)
        case .skills:
            loadSkills(force: true)
        case .policies:
            loadPolicies(force: true)
        case .contexts, .prompts:
            break
        }
    }

    func selectCompositionMode(_ mode: GuidelineCompositionMode) {
        guard compositionMode != mode else { return }
        compositionMode = mode
        loadComposition(force: true)
    }

    func selectCompositionTarget(_ target: GuidelineCompositionTarget) {
        guard compositionTarget != target else { return }
        compositionTarget = target
        loadComposition(force: true)
    }

    func selectCompositionHarness(_ harness: GuidelineCompositionHarness) {
        guard compositionHarness != harness else { return }
        compositionHarness = harness
        loadComposition(force: true)
    }

    func refreshActiveSection() {
        if availableProjects.isEmpty && selectedSection != .policies {
            loadPolicies(force: true)
        }
        loadActiveSection(force: true)
    }

    func loadActiveSection(force: Bool) {
        switch selectedSection {
        case .productSpec:
            // Always re-read: cards resolved elsewhere may have changed the document.
            productSpec.load(projectId: selectedProjectId)
        case .contexts:
            loadContexts(force: force)
        case .prompts:
            loadPrompts(force: force)
        case .composition:
            loadComposition(force: force)
        case .skills:
            loadSkills(force: force)
        case .policies:
            loadPolicies(force: force)
        }
    }

    func loadContexts(force: Bool) {
        if !force && contextsCatalog != nil { return }
        contextsGen &+= 1
        let gen = contextsGen
        isLoadingContexts = true
        contextsError = nil
        let coreRef = self.core

        Task.detached(priority: .userInitiated) {
            do {
                let catalog = try coreRef.listContexts()
                await MainActor.run {
                    guard self.contextsGen == gen else { return }
                    self.contextsCatalog = catalog
                    self.isLoadingContexts = false
                }
            } catch {
                await MainActor.run {
                    guard self.contextsGen == gen else { return }
                    self.isLoadingContexts = false
                    self.contextsError = Self.describe(error)
                }
            }
        }
    }

    func loadPrompts(force: Bool) {
        if !force && promptsCatalog != nil { return }
        promptsGen &+= 1
        let gen = promptsGen
        isLoadingPrompts = true
        promptsError = nil
        let coreRef = self.core

        Task.detached(priority: .userInitiated) {
            do {
                let catalog = try coreRef.listSystemPrompts()
                await MainActor.run {
                    guard self.promptsGen == gen else { return }
                    self.promptsCatalog = catalog
                    self.isLoadingPrompts = false
                }
            } catch {
                await MainActor.run {
                    guard self.promptsGen == gen else { return }
                    self.isLoadingPrompts = false
                    self.promptsError = Self.describe(error)
                }
            }
        }
    }

    func loadComposition(force: Bool) {
        if !force {
            if compositionMode == .preview && composedPreview != nil { return }
            if compositionMode == .transparency && compositionReport != nil { return }
        }
        compositionGen &+= 1
        let gen = compositionGen
        isLoadingComposition = true
        compositionError = nil

        let coreRef = self.core
        let mode = compositionMode
        let projectId = selectedProjectId
        let target = compositionTarget
        let harness = target.supportsHarnessSelection ? compositionHarness.rawValue : nil

        Task.detached(priority: .userInitiated) {
            do {
                switch mode {
                case .preview:
                    let preview = try coreRef.previewComposedContexts(
                        projectId: projectId,
                        target: target.rawValue,
                        harness: harness,
                        model: nil,
                        profileId: nil
                    )
                    await MainActor.run {
                        guard self.compositionGen == gen else { return }
                        self.composedPreview = preview
                        self.isLoadingComposition = false
                    }
                case .transparency:
                    let report = try coreRef.inspectContextComposition(
                        projectId: projectId,
                        targetRole: target.inspectRole,
                        harness: harness
                    )
                    await MainActor.run {
                        guard self.compositionGen == gen else { return }
                        self.compositionReport = report
                        self.isLoadingComposition = false
                    }
                }
            } catch {
                await MainActor.run {
                    guard self.compositionGen == gen else { return }
                    self.isLoadingComposition = false
                    self.compositionError = Self.describe(error)
                }
            }
        }
    }

    func loadSkills(force: Bool) {
        let pid = selectedProjectId
        if !force && hasLoadedSkills && skillsProjectKey == pid { return }
        skillsGen &+= 1
        let gen = skillsGen
        isLoadingSkills = true
        skillsError = nil
        let coreRef = self.core

        Task.detached(priority: .userInitiated) {
            do {
                let fetched = try coreRef.listAvailableSkills(projectId: pid)
                await MainActor.run {
                    guard self.skillsGen == gen else { return }
                    self.skills = fetched
                    self.skillsProjectKey = pid
                    self.hasLoadedSkills = true
                    self.isLoadingSkills = false
                    if self.skillsSourceFilter != "all",
                       !fetched.contains(where: { $0.source == self.skillsSourceFilter }) {
                        self.skillsSourceFilter = "all"
                    }
                }
            } catch {
                await MainActor.run {
                    guard self.skillsGen == gen else { return }
                    self.isLoadingSkills = false
                    self.skillsError = Self.describe(error)
                }
            }
        }
    }

    func loadPolicies(force: Bool) {
        let pid = selectedProjectId
        if !force && policies != nil && policiesProjectKey == pid { return }
        policiesGen &+= 1
        let gen = policiesGen
        isLoadingPolicies = true
        policiesError = nil
        let coreRef = self.core

        Task.detached(priority: .userInitiated) {
            do {
                let fetched = try coreRef.getRuntimePolicies(projectId: pid)
                await MainActor.run {
                    guard self.policiesGen == gen else { return }
                    self.policies = fetched
                    self.policiesProjectKey = pid
                    if pid == nil {
                        self.availableProjects = fetched.projects.map {
                            GuidelineProjectOption(
                                id: $0.projectId,
                                name: $0.projectName.isEmpty ? $0.projectId : $0.projectName
                            )
                        }
                    } else if self.availableProjects.isEmpty {
                        self.availableProjects = fetched.projects.map {
                            GuidelineProjectOption(
                                id: $0.projectId,
                                name: $0.projectName.isEmpty ? $0.projectId : $0.projectName
                            )
                        }
                    }
                    self.isLoadingPolicies = false
                }
            } catch {
                await MainActor.run {
                    guard self.policiesGen == gen else { return }
                    self.isLoadingPolicies = false
                    self.policiesError = Self.describe(error)
                }
            }
        }
    }

    // MARK: - Document & SKILL.md Reader

    func openDocument(_ doc: GuidelineReaderDocument) {
        activeDocument = doc
    }

    func openSkill(name: String, source: String? = nil) {
        let reqID = "skill-\(UUID().uuidString)"
        let projectId = selectedProjectId
        activeDocument = GuidelineReaderDocument(
            id: reqID,
            title: name,
            subtitle: source.map { "Leader FS · \($0)" } ?? "Leader filesystem skill",
            badges: [GuidelineReaderBadge(label: "SKILL.md", tone: .cyan, isMonospaced: true)],
            content: "",
            alternateContent: nil,
            primaryToggleLabel: "Formatted",
            alternateToggleLabel: "Raw",
            isLoading: true,
            errorMessage: nil,
            retrySkillName: name,
            retrySkillSource: source
        )

        let coreRef = self.core
        Task.detached(priority: .userInitiated) {
            do {
                let skill = try coreRef.getSkillContent(
                    skillName: name,
                    projectId: projectId,
                    source: source
                )
                await MainActor.run {
                    guard self.activeDocument?.id == reqID else { return }
                    var badges: [GuidelineReaderBadge] = [
                        GuidelineReaderBadge(label: skill.source, tone: .cyan),
                        GuidelineReaderBadge(
                            label: "~\(skill.estimatedTokens.formatted()) tok",
                            tone: .neutral,
                            isMonospaced: true
                        ),
                        GuidelineReaderBadge(
                            label: "\(skill.chars.formatted()) chars",
                            tone: .neutral,
                            isMonospaced: true
                        ),
                    ]
                    if skill.truncated {
                        badges.append(GuidelineReaderBadge(label: "Truncated", tone: .yellow))
                    }
                    if !skill.path.isEmpty {
                        badges.append(GuidelineReaderBadge(label: skill.path, tone: .neutral, isMonospaced: true))
                    }
                    self.activeDocument = GuidelineReaderDocument(
                        id: reqID,
                        title: skill.name,
                        subtitle: skill.description.isEmpty ? "Leader filesystem SKILL.md" : skill.description,
                        badges: badges,
                        content: skill.contentMd,
                        alternateContent: nil,
                        primaryToggleLabel: "Formatted",
                        alternateToggleLabel: "Raw",
                        isLoading: false,
                        errorMessage: nil,
                        retrySkillName: name,
                        retrySkillSource: source
                    )
                }
            } catch {
                await MainActor.run {
                    guard self.activeDocument?.id == reqID else { return }
                    self.activeDocument?.isLoading = false
                    self.activeDocument?.errorMessage = Self.describe(error)
                }
            }
        }
    }

    // MARK: - Filtered Collections & Formatting Helpers

    var filteredComposableContexts: [MobileComposableContext] {
        guard let catalog = contextsCatalog else { return [] }
        let sourceList: [MobileComposableContext]
        switch contextsFilter {
        case .playbooks:
            sourceList = catalog.drivingPlaybooks
        case .templates:
            sourceList = catalog.templates
        case .builtin:
            return []
        case .all, .guardrail, .law, .guidance, .capability:
            sourceList = catalog.contexts.filter { ctx in
                if contextsFilter != .all,
                   ctx.kind.lowercased() != contextsFilter.rawValue {
                    return false
                }
                return matchesSelectedProject(ctx)
            }
        }
        let q = contextsSearch.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return sourceList }
        return sourceList.filter { ctx in
            ctx.id.lowercased().contains(q)
                || ctx.name.lowercased().contains(q)
                || ctx.description.lowercased().contains(q)
                || ctx.directive.lowercased().contains(q)
                || ctx.skills.contains { $0.lowercased().contains(q) }
                || ctx.targets.contains { $0.lowercased().contains(q) }
        }
    }

    var filteredBuiltinProcessContexts: [MobileProcessContextSpec] {
        guard contextsFilter == .builtin, let catalog = contextsCatalog else { return [] }
        let q = contextsSearch.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return catalog.processContexts }
        return catalog.processContexts.filter { spec in
            spec.id.lowercased().contains(q)
                || spec.name.lowercased().contains(q)
                || spec.description.lowercased().contains(q)
                || spec.directive.lowercased().contains(q)
                || spec.autoTools.contains { $0.lowercased().contains(q) }
        }
    }

    var promptCategories: [String] {
        guard let entries = promptsCatalog?.entries else { return [] }
        let unique = Set(entries.map(\.category).filter { !$0.isEmpty })
        return unique.sorted()
    }

    var overriddenPromptCount: Int {
        promptsCatalog?.entries.filter(\.isOverridden).count ?? 0
    }

    var filteredPrompts: [MobileSystemPromptEntry] {
        guard let entries = promptsCatalog?.entries else { return [] }
        let q = promptsSearch.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return entries.filter { entry in
            if promptsCategoryFilter == "overridden" && !entry.isOverridden {
                return false
            }
            if promptsCategoryFilter != "all"
                && promptsCategoryFilter != "overridden"
                && entry.category != promptsCategoryFilter {
                return false
            }
            guard !q.isEmpty else { return true }
            return entry.id.lowercased().contains(q)
                || entry.title.lowercased().contains(q)
                || entry.buildingLabel.lowercased().contains(q)
                || entry.roleId.lowercased().contains(q)
                || entry.category.lowercased().contains(q)
                || entry.sourceCrate.lowercased().contains(q)
                || entry.sourceFile.lowercased().contains(q)
                || entry.summary.lowercased().contains(q)
                || entry.promptText.lowercased().contains(q)
        }
    }

    var skillSourceBuckets: [GuidelineSkillSourceBucket] {
        var counts: [String: Int] = [:]
        for skill in skills {
            let key = skill.source.isEmpty ? "unknown" : skill.source
            counts[key, default: 0] += 1
        }
        return counts
            .map { GuidelineSkillSourceBucket(source: $0.key, count: $0.value) }
            .sorted { $0.source < $1.source }
    }

    var filteredSkills: [MobileAvailableSkill] {
        let q = skillsSearch.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return skills.filter { skill in
            if skillsSourceFilter != "all" && skill.source != skillsSourceFilter {
                return false
            }
            guard !q.isEmpty else { return true }
            return skill.name.lowercased().contains(q)
                || skill.description.lowercased().contains(q)
                || skill.source.lowercased().contains(q)
                || skill.path.lowercased().contains(q)
        }
    }

    private func matchesSelectedProject(_ ctx: MobileComposableContext) -> Bool {
        guard let pid = selectedProjectId, !pid.isEmpty else { return true }
        let scope = ctx.scope.lowercased()
        if scope == "global" {
            return !ctx.excludedProjects.contains(pid)
        }
        if scope == "projects" || scope == "project_bound" {
            return ctx.boundProjects.contains(pid)
        }
        return true
    }

    static func badgeTone(forContextKind kind: String) -> GuidelineReaderBadge.Tone {
        switch kind.lowercased() {
        case "guardrail": return .red
        case "law": return .orange
        case "guidance": return .cyan
        case "capability": return .purple
        default: return .neutral
        }
    }

    static func formatByteCount(_ bytes: UInt64) -> String {
        if bytes >= 1024 * 1024 {
            let mib = Double(bytes) / (1024.0 * 1024.0)
            return String(format: "%.1f MiB", mib)
        }
        if bytes >= 1024 {
            return "\(bytes / 1024) KiB"
        }
        return "\(bytes) B"
    }

    func reset() {
        contextsGen &+= 1
        promptsGen &+= 1
        compositionGen &+= 1
        skillsGen &+= 1
        policiesGen &+= 1

        selectedSection = .contexts
        selectedProjectId = nil
        availableProjects = []

        contextsCatalog = nil
        isLoadingContexts = false
        contextsError = nil
        contextsSearch = ""
        contextsFilter = .all

        promptsCatalog = nil
        isLoadingPrompts = false
        promptsError = nil
        promptsSearch = ""
        promptsCategoryFilter = "all"

        compositionMode = .preview
        compositionTarget = .builders
        compositionHarness = .codex
        composedPreview = nil
        compositionReport = nil
        isLoadingComposition = false
        compositionError = nil

        skills = []
        hasLoadedSkills = false
        skillsProjectKey = nil
        isLoadingSkills = false
        skillsError = nil
        skillsSearch = ""
        skillsSourceFilter = "all"

        policies = nil
        policiesProjectKey = nil
        isLoadingPolicies = false
        policiesError = nil

        activeDocument = nil
        productSpec.reset()
    }

    private static func describe(_ error: Error) -> String {
        if let err = error as? MobileClientError {
            switch err {
            case .Unauthorized(let msg):
                return "Read-only token / unauthorized: \(msg)"
            case .InvalidInput(let msg),
                 .Network(let msg),
                 .Protocol(let msg):
                return msg
            }
        }
        return error.localizedDescription
    }
}
