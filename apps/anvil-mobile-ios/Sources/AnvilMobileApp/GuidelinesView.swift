import SwiftUI

/// Native SwiftUI Guidelines tab backed by `anvil-mobile-core` UniFFI `/v1/rpc` read bindings
/// (Leader-forwarded cleanly even when connected to a Follower node).
///
/// Covers the editable Product Spec plus five read-only sections:
/// 1. Contexts (strictly read-only for paired `[View, Execute]` tokens)
/// 2. System Prompts (including Active Override vs Canonical Baseline inspection)
/// 3. Composition (interactive tap chips for Project, Role, Harness, and Token Breakdown)
/// 4. Skills (Leader filesystem catalog + full `SKILL.md` reader)
/// 5. Policies (consolidated Leader ops, cluster, runtime, and per-project policies)
struct GuidelinesView: View {
    let store: ChatStore
    @Bindable var guidelines: GuidelinesStore

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if store.connectionPhase != .connected {
                    connectionBanner
                }

                projectScopeBar
                sectionTabBar

                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 12) {
                        switch guidelines.selectedSection {
                        case .productSpec:
                            GuidelineProductSpecSectionView(
                                guidelines: guidelines,
                                store: guidelines.productSpec
                            )
                        case .contexts:
                            GuidelineContextsSectionView(guidelines: guidelines)
                        case .prompts:
                            GuidelinePromptsSectionView(guidelines: guidelines)
                        case .composition:
                            GuidelineCompositionSectionView(guidelines: guidelines)
                        case .skills:
                            GuidelineSkillsSectionView(guidelines: guidelines)
                        case .policies:
                            GuidelinePoliciesSectionView(guidelines: guidelines)
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 12)
                }
                .refreshable {
                    guidelines.refreshActiveSection()
                }
            }
            .background(GuidelineTheme.background)
            .navigationTitle("Guidelines")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    if guidelines.selectedSection != .productSpec {
                        GuidelineBadgePill(label: "Read-Only", tone: .cyan)
                            .accessibilityLabel("Read-only access; editing requires Admin scope")
                    }
                }

                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        guidelines.refreshActiveSection()
                    } label: {
                        if guidelines.isActiveSectionLoading {
                            ProgressView()
                                .controlSize(.small)
                                .tint(.orange)
                        } else {
                            Image(systemName: "arrow.clockwise")
                                .foregroundStyle(.orange)
                        }
                    }
                    .accessibilityLabel("Refresh guidelines")
                }
            }
            .sheet(item: $guidelines.activeDocument) { doc in
                GuidelineReaderSheetView(document: doc) { skillName, source in
                    guidelines.openSkill(name: skillName, source: source)
                }
            }
            .onAppear {
                guidelines.onTabOpened()
            }
        }
    }

    private var connectionBanner: some View {
        HStack(spacing: 10) {
            Image(systemName: store.connectionPhase == .authFailed ? "lock.slash" : "wifi.exclamationmark")
                .foregroundStyle(store.connectionPhase == .authFailed ? .red : .orange)
            Text(connectionStatusText)
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button("Reconnect") {
                store.reconnect()
            }
            .font(.caption.weight(.semibold))
            .buttonStyle(.bordered)
            .tint(.orange)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Color.orange.opacity(0.10))
        .overlay(alignment: .bottom) {
            Divider().overlay(Color.white.opacity(0.08))
        }
    }

    private var connectionStatusText: String {
        switch store.connectionPhase {
        case .connected:
            return "Connected"
        case .connecting:
            return "Connecting to daemon…"
        case .reconnecting:
            return "Reconnecting to daemon…"
        case .authFailed:
            return "Authentication failed. Re-pair device to read guidelines."
        case .disconnected:
            return "Daemon offline. Reconnect to refresh guidelines from Leader."
        }
    }

    private var projectScopeBar: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                GuidelineTapChip(
                    label: "All Projects",
                    isSelected: guidelines.selectedProjectId == nil,
                    accent: .orange
                ) {
                    guidelines.selectProject(nil)
                }

                ForEach(guidelines.availableProjects) { project in
                    GuidelineTapChip(
                        label: project.name,
                        isSelected: guidelines.selectedProjectId == project.id,
                        accent: .orange
                    ) {
                        guidelines.selectProject(project.id)
                    }
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
        }
        .scrollIndicators(.hidden)
        .background(Color.white.opacity(0.02))
        .overlay(alignment: .bottom) {
            Divider().overlay(Color.white.opacity(0.06))
        }
    }

    private var sectionTabBar: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                ForEach(GuidelineSection.allCases) { section in
                    let isSelected = guidelines.selectedSection == section
                    Button {
                        guidelines.selectSection(section)
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: section.systemImage)
                                .font(.caption.weight(.semibold))
                            Text(section.title)
                                .font(.subheadline.weight(.semibold))
                        }
                        .foregroundStyle(isSelected ? .white : .secondary)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .frame(minHeight: 38)
                        .background(
                            isSelected ? Color.orange.opacity(0.24) : Color.white.opacity(0.05),
                            in: Capsule()
                        )
                        .overlay(
                            Capsule()
                                .stroke(
                                    isSelected ? Color.orange.opacity(0.65) : Color.white.opacity(0.08),
                                    lineWidth: 1
                                )
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
        }
        .scrollIndicators(.hidden)
        .background(Color.white.opacity(0.03))
        .overlay(alignment: .bottom) {
            Divider().overlay(Color.white.opacity(0.08))
        }
    }
}

// MARK: - Section 1: Contexts

private struct GuidelineContextsSectionView: View {
    @Bindable var guidelines: GuidelinesStore

    var body: some View {
        GuidelineInfoBanner(
            icon: "lock.shield",
            text: "Read-only mode ([View, Execute] token). Context edits and toggles require an Admin token.",
            tone: .cyan
        )

        if let error = guidelines.contextsError {
            GuidelineErrorCard(message: error) {
                guidelines.loadContexts(force: true)
            }
        } else if guidelines.isLoadingContexts && guidelines.contextsCatalog == nil {
            GuidelineLoadingCard(message: "Loading contexts from Leader…")
        } else if let catalog = guidelines.contextsCatalog {
            let enabledCount = catalog.contexts.filter(\.enabled).count
            HStack(spacing: 8) {
                GuidelineStatBox(value: "\(enabledCount)/\(catalog.contexts.count)", label: "Active Contexts")
                GuidelineStatBox(value: "\(catalog.processContexts.count)", label: "Built-in Caps")
                GuidelineStatBox(value: "\(catalog.drivingPlaybooks.count)", label: "Playbooks")
            }

            GuidelineSearchField(
                placeholder: "Filter contexts by name, id, directive, skill…",
                text: $guidelines.contextsSearch
            )

            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    ForEach(GuidelineContextFilter.allCases) { filter in
                        GuidelineTapChip(
                            label: filterLabel(for: filter, catalog: catalog),
                            isSelected: guidelines.contextsFilter == filter,
                            accent: .orange
                        ) {
                            guidelines.contextsFilter = filter
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)

            if guidelines.contextsFilter == .builtin {
                let items = guidelines.filteredBuiltinProcessContexts
                if items.isEmpty {
                    GuidelineEmptyCard(message: "No built-in capabilities match this filter.")
                } else {
                    ForEach(items, id: \.id) { spec in
                        BuiltinProcessContextCard(spec: spec) {
                            guidelines.openDocument(
                                GuidelineReaderDocument(
                                    id: "builtin-\(spec.id)",
                                    title: spec.name.isEmpty ? spec.id : spec.name,
                                    subtitle: "CAPABILITY · builtin · \(spec.id)",
                                    badges: [
                                        GuidelineReaderBadge(label: "CAPABILITY", tone: .purple),
                                        GuidelineReaderBadge(label: "builtin", tone: .neutral),
                                        GuidelineReaderBadge(label: spec.id, tone: .neutral, isMonospaced: true),
                                    ],
                                    content: spec.directive.isEmpty ? spec.description : spec.directive,
                                    alternateContent: nil,
                                    primaryToggleLabel: "Formatted",
                                    alternateToggleLabel: "Raw",
                                    isLoading: false,
                                    errorMessage: nil,
                                    retrySkillName: nil,
                                    retrySkillSource: nil
                                )
                            )
                        }
                    }
                }
            } else {
                let items = guidelines.filteredComposableContexts
                if items.isEmpty {
                    GuidelineEmptyCard(message: "No contexts match this filter.")
                } else {
                    ForEach(items, id: \.id) { ctx in
                        ComposableContextCard(
                            context: ctx,
                            onInspect: {
                                let kindUpper = ctx.kind.isEmpty ? "LAW" : ctx.kind.uppercased()
                                var badges: [GuidelineReaderBadge] = [
                                    GuidelineReaderBadge(
                                        label: kindUpper,
                                        tone: GuidelinesStore.badgeTone(forContextKind: ctx.kind)
                                    ),
                                    GuidelineReaderBadge(label: "p=\(ctx.priority)", tone: .neutral, isMonospaced: true),
                                ]
                                if !ctx.origin.isEmpty {
                                    badges.append(GuidelineReaderBadge(label: ctx.origin, tone: .neutral))
                                }
                                for target in GuidelineHelpers.uniqueStrings(ctx.targets) {
                                    badges.append(
                                        GuidelineReaderBadge(
                                            id: "t-\(target)",
                                            label: "target:\(target)",
                                            tone: .neutral,
                                            isMonospaced: true
                                        )
                                    )
                                }
                                guidelines.openDocument(
                                    GuidelineReaderDocument(
                                        id: "ctx-\(ctx.id)",
                                        title: ctx.name.isEmpty ? ctx.id : ctx.name,
                                        subtitle: "\(kindUpper) · \(ctx.scope.isEmpty ? "global" : ctx.scope) · \(ctx.id)",
                                        badges: badges,
                                        content: ctx.directive.isEmpty ? ctx.description : ctx.directive,
                                        alternateContent: nil,
                                        primaryToggleLabel: "Formatted",
                                        alternateToggleLabel: "Raw",
                                        isLoading: false,
                                        errorMessage: nil,
                                        retrySkillName: nil,
                                        retrySkillSource: nil
                                    )
                                )
                            },
                            onOpenSkill: { skillName in
                                guidelines.openSkill(name: skillName, source: nil)
                            }
                        )
                    }
                }
            }
        }
    }

    private func filterLabel(
        for filter: GuidelineContextFilter,
        catalog: MobileContextsCatalog
    ) -> String {
        switch filter {
        case .builtin:
            return "Built-in (\(catalog.processContexts.count))"
        case .playbooks:
            return "Playbooks (\(catalog.drivingPlaybooks.count))"
        case .templates:
            return "Templates (\(catalog.templates.count))"
        default:
            return filter.label
        }
    }
}

private struct ComposableContextCard: View {
    let context: MobileComposableContext
    let onInspect: () -> Void
    let onOpenSkill: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button(action: onInspect) {
                VStack(alignment: .leading, spacing: 8) {
                    GuidelineBadgeRow(badges: headerBadges)

                    Text(context.name.isEmpty ? context.id : context.name)
                        .font(.headline)
                        .foregroundStyle(.primary)
                        .frame(maxWidth: .infinity, alignment: .leading)

                    if !context.description.isEmpty {
                        Text(context.description)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }

                    GuidelineBadgeRow(badges: metadataBadges)

                    if !context.directive.isEmpty {
                        Text(directivePreview)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(4)
                            .padding(8)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color.black.opacity(0.24), in: RoundedRectangle(cornerRadius: 8))
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if !context.skills.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(GuidelineHelpers.uniqueStrings(context.skills), id: \.self) { skill in
                            Button {
                                onOpenSkill(skill)
                            } label: {
                                Label("skill:\(skill)", systemImage: "doc.text")
                                    .font(.caption2.monospaced().weight(.semibold))
                                    .foregroundStyle(Color(red: 0.49, green: 0.83, blue: 0.99))
                                    .padding(.horizontal, 9)
                                    .padding(.vertical, 5)
                                    .background(Color.cyan.opacity(0.16), in: Capsule())
                                    .overlay(
                                        Capsule().stroke(Color.cyan.opacity(0.35), lineWidth: 1)
                                    )
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .scrollIndicators(.hidden)
            }
        }
        .padding(12)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )
        .opacity(context.enabled ? 1.0 : 0.58)
    }

    private var headerBadges: [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "kind",
                label: (context.kind.isEmpty ? "law" : context.kind).uppercased(),
                tone: GuidelinesStore.badgeTone(forContextKind: context.kind)
            ),
            GuidelineReaderBadge(id: "priority", label: "p=\(context.priority)", tone: .neutral, isMonospaced: true),
        ]
        if !context.scope.isEmpty {
            result.append(GuidelineReaderBadge(id: "scope", label: context.scope, tone: .neutral))
        }
        if !context.enabled {
            result.append(GuidelineReaderBadge(id: "disabled", label: "disabled", tone: .yellow))
        }
        if !context.origin.isEmpty {
            result.append(GuidelineReaderBadge(id: "origin", label: context.origin, tone: .neutral))
        }
        return result
    }

    private var metadataBadges: [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = []
        if !context.id.isEmpty {
            result.append(GuidelineReaderBadge(id: "id", label: context.id, tone: .neutral, isMonospaced: true))
        }
        for target in GuidelineHelpers.uniqueStrings(Array(context.targets.prefix(4))) {
            result.append(GuidelineReaderBadge(id: "t-\(target)", label: "target:\(target)", tone: .neutral, isMonospaced: true))
        }
        for project in GuidelineHelpers.uniqueStrings(Array(context.boundProjects.prefix(3))) {
            result.append(GuidelineReaderBadge(id: "p-\(project)", label: "proj:\(project)", tone: .orange, isMonospaced: true))
        }
        return result
    }

    private var directivePreview: String {
        let trimmed = context.directive.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.count > 260 {
            return String(trimmed.prefix(260)) + "…"
        }
        return trimmed
    }
}

private struct BuiltinProcessContextCard: View {
    let spec: MobileProcessContextSpec
    let onInspect: () -> Void

    var body: some View {
        Button(action: onInspect) {
            VStack(alignment: .leading, spacing: 8) {
                GuidelineBadgeRow(badges: [
                    GuidelineReaderBadge(id: "cap", label: "CAPABILITY", tone: .purple),
                    GuidelineReaderBadge(id: "builtin", label: "builtin", tone: .neutral),
                    GuidelineReaderBadge(id: "id", label: spec.id, tone: .neutral, isMonospaced: true),
                ])

                Text(spec.name.isEmpty ? spec.id : spec.name)
                    .font(.headline)
                    .foregroundStyle(.primary)
                    .frame(maxWidth: .infinity, alignment: .leading)

                if !spec.description.isEmpty {
                    Text(spec.description)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }

                if !spec.autoTools.isEmpty {
                    GuidelineBadgeRow(
                        badges: GuidelineHelpers.uniqueStrings(Array(spec.autoTools.prefix(5))).map {
                            GuidelineReaderBadge(id: "tool-\($0)", label: "tool:\($0)", tone: .cyan, isMonospaced: true)
                        }
                    )
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
            .overlay(
                RoundedRectangle(cornerRadius: 14)
                    .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - Section 2: System Prompts

private struct GuidelinePromptsSectionView: View {
    @Bindable var guidelines: GuidelinesStore

    var body: some View {
        if let error = guidelines.promptsError {
            GuidelineErrorCard(message: error) {
                guidelines.loadPrompts(force: true)
            }
        } else if guidelines.isLoadingPrompts && guidelines.promptsCatalog == nil {
            GuidelineLoadingCard(message: "Loading system prompts from Leader…")
        } else if let catalog = guidelines.promptsCatalog {
            let overriddenCount = guidelines.overriddenPromptCount
            HStack(spacing: 8) {
                GuidelineStatBox(value: "\(catalog.totalPrompts)", label: "Prompts")
                GuidelineStatBox(value: "~\(catalog.totalEstimatedTokens.formatted())", label: "Est. Tokens")
                GuidelineStatBox(value: "\(overriddenCount)", label: "Overrides")
            }

            GuidelineSearchField(
                placeholder: "Search prompts by title, building, crate, text…",
                text: $guidelines.promptsSearch
            )

            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    GuidelineTapChip(
                        label: "All (\(catalog.entries.count))",
                        isSelected: guidelines.promptsCategoryFilter == "all",
                        accent: .orange
                    ) {
                        guidelines.promptsCategoryFilter = "all"
                    }

                    if overriddenCount > 0 {
                        GuidelineTapChip(
                            label: "Overridden (\(overriddenCount))",
                            isSelected: guidelines.promptsCategoryFilter == "overridden",
                            accent: .orange
                        ) {
                            guidelines.promptsCategoryFilter = "overridden"
                        }
                    }

                    ForEach(guidelines.promptCategories, id: \.self) { category in
                        GuidelineTapChip(
                            label: category,
                            isSelected: guidelines.promptsCategoryFilter == category,
                            accent: .orange
                        ) {
                            guidelines.promptsCategoryFilter = category
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)

            let filtered = guidelines.filteredPrompts
            if filtered.isEmpty {
                GuidelineEmptyCard(message: "No system prompts match this filter.")
            } else {
                ForEach(filtered, id: \.id) { prompt in
                    SystemPromptCard(prompt: prompt) {
                        var badges: [GuidelineReaderBadge] = [
                            GuidelineReaderBadge(
                                id: "bld",
                                label: prompt.buildingLabel.isEmpty ? prompt.buildingId : prompt.buildingLabel,
                                tone: .cyan
                            ),
                            GuidelineReaderBadge(
                                id: "tok",
                                label: "~\(prompt.estimatedTokens.formatted()) tok · \(prompt.chars.formatted()) chars",
                                tone: .neutral,
                                isMonospaced: true
                            ),
                            GuidelineReaderBadge(
                                id: "src",
                                label: "\(prompt.sourceCrate)/\(prompt.sourceFile) :: \(prompt.sourceSymbol)",
                                tone: .neutral,
                                isMonospaced: true
                            ),
                        ]
                        if !prompt.injectionChannel.isEmpty {
                            badges.append(
                                GuidelineReaderBadge(id: "chan", label: prompt.injectionChannel, tone: .neutral, isMonospaced: true)
                            )
                        }
                        if prompt.isOverridden {
                            badges.append(
                                GuidelineReaderBadge(id: "ovr", label: "Override v\(max(prompt.overrideVersion, 1))", tone: .orange)
                            )
                        }
                        if prompt.pinnedByOperator {
                            badges.append(GuidelineReaderBadge(id: "pin", label: "Pinned", tone: .yellow))
                        }

                        let subtitle: String
                        if let rationale = prompt.overrideRationale, !rationale.isEmpty {
                            subtitle = "Override rationale: \(rationale)"
                        } else {
                            subtitle = prompt.summary.isEmpty ? prompt.id : prompt.summary
                        }

                        guidelines.openDocument(
                            GuidelineReaderDocument(
                                id: "prompt-\(prompt.id)",
                                title: prompt.title.isEmpty ? prompt.id : prompt.title,
                                subtitle: subtitle,
                                badges: badges,
                                content: prompt.promptText,
                                alternateContent: prompt.isOverridden ? prompt.canonicalBaseline : nil,
                                primaryToggleLabel: "Active Override",
                                alternateToggleLabel: "Canonical Baseline",
                                isLoading: false,
                                errorMessage: nil,
                                retrySkillName: nil,
                                retrySkillSource: nil
                            )
                        )
                    }
                }
            }
        }
    }
}

private struct SystemPromptCard: View {
    let prompt: MobileSystemPromptEntry
    let onInspect: () -> Void

    var body: some View {
        Button(action: onInspect) {
            VStack(alignment: .leading, spacing: 8) {
                GuidelineBadgeRow(badges: headerBadges)

                Text(prompt.title.isEmpty ? prompt.id : prompt.title)
                    .font(.headline)
                    .foregroundStyle(.primary)
                    .frame(maxWidth: .infinity, alignment: .leading)

                if !prompt.summary.isEmpty {
                    Text(prompt.summary)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }

                GuidelineBadgeRow(badges: locationBadges)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
            .overlay(
                RoundedRectangle(cornerRadius: 14)
                    .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private var headerBadges: [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "bld",
                label: prompt.buildingLabel.isEmpty ? prompt.buildingId : prompt.buildingLabel,
                tone: .cyan
            ),
        ]
        if !prompt.category.isEmpty {
            result.append(GuidelineReaderBadge(id: "cat", label: prompt.category, tone: .neutral))
        }
        result.append(
            GuidelineReaderBadge(
                id: "tok",
                label: "~\(prompt.estimatedTokens.formatted()) tok",
                tone: .neutral,
                isMonospaced: true
            )
        )
        if prompt.isOverridden {
            result.append(
                GuidelineReaderBadge(id: "ovr", label: "Override v\(max(prompt.overrideVersion, 1))", tone: .orange)
            )
        }
        if prompt.pinnedByOperator {
            result.append(GuidelineReaderBadge(id: "pin", label: "Pinned", tone: .yellow))
        }
        return result
    }

    private var locationBadges: [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "src",
                label: "\(prompt.sourceCrate)/\(prompt.sourceFile)",
                tone: .neutral,
                isMonospaced: true
            ),
        ]
        if !prompt.injectionChannel.isEmpty {
            result.append(
                GuidelineReaderBadge(id: "chan", label: prompt.injectionChannel, tone: .neutral, isMonospaced: true)
            )
        }
        return result
    }
}

// MARK: - Shared Guidelines UI Primitives

enum GuidelineTheme {
    static let background = Color(red: 0.035, green: 0.048, blue: 0.072)
    static let cardBackground = Color(red: 0.075, green: 0.095, blue: 0.135)
    static let cardBorder = Color.white.opacity(0.09)
}

enum GuidelineHelpers {
    static func uniqueStrings(_ values: [String]) -> [String] {
        var seen = Set<String>()
        var result: [String] = []
        result.reserveCapacity(values.count)
        for value in values where !value.isEmpty {
            if seen.insert(value).inserted {
                result.append(value)
            }
        }
        return result
    }
}

struct GuidelineTapChip: View {
    let label: String
    let isSelected: Bool
    var accent: Color = .orange
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(isSelected ? .white : .secondary)
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
                .frame(minHeight: 34)
                .background(
                    isSelected ? accent.opacity(0.24) : Color.white.opacity(0.06),
                    in: Capsule()
                )
                .overlay(
                    Capsule()
                        .stroke(
                            isSelected ? accent.opacity(0.70) : Color.white.opacity(0.10),
                            lineWidth: 1
                        )
                )
        }
        .buttonStyle(.plain)
    }
}

struct GuidelineBadgeRow: View {
    let badges: [GuidelineReaderBadge]

    var body: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 6) {
                ForEach(badges) { badge in
                    GuidelineBadgePill(
                        label: badge.label,
                        tone: badge.tone,
                        isMonospaced: badge.isMonospaced
                    )
                }
            }
        }
        .scrollIndicators(.hidden)
    }
}

struct GuidelineStatBox: View {
    let value: String
    let label: String

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(value)
                .font(.headline.monospacedDigit())
                .foregroundStyle(.primary)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
            Text(label)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 9)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )
    }
}

struct GuidelineSearchField: View {
    let placeholder: String
    @Binding var text: String

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            TextField(placeholder, text: $text)
                .font(.subheadline)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            if !text.isEmpty {
                Button {
                    text = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Clear search")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(Color.white.opacity(0.10), lineWidth: 1)
        )
    }
}

struct GuidelineInfoBanner: View {
    let icon: String
    let text: String
    var tone: GuidelineReaderBadge.Tone = .cyan

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: icon)
                .font(.subheadline)
                .foregroundStyle(tintColor)
                .padding(.top, 1)
            Text(text)
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(10)
        .background(tintColor.opacity(0.10), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(tintColor.opacity(0.28), lineWidth: 1)
        )
    }

    private var tintColor: Color {
        switch tone {
        case .cyan: return .cyan
        case .orange: return .orange
        case .red: return .red
        case .green: return .green
        case .yellow: return .yellow
        case .purple: return .purple
        case .neutral: return .secondary
        }
    }
}

struct GuidelineErrorCard: View {
    let message: String
    let onRetry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label("Request Failed", systemImage: "exclamationmark.triangle.fill")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.red)
            Text(message)
                .font(.caption)
                .foregroundStyle(.secondary)
            Button("Retry", action: onRetry)
                .font(.caption.weight(.semibold))
                .buttonStyle(.borderedProminent)
                .tint(.orange)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.red.opacity(0.10), in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(Color.red.opacity(0.32), lineWidth: 1)
        )
    }
}

struct GuidelineLoadingCard: View {
    let message: String

    var body: some View {
        HStack(spacing: 12) {
            ProgressView()
                .tint(.orange)
            Text(message)
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )
    }
}

struct GuidelineEmptyCard: View {
    let message: String

    var body: some View {
        Text(message)
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .center)
            .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
            .overlay(
                RoundedRectangle(cornerRadius: 14)
                    .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
            )
    }
}

struct GuidelineSectionHeader: View {
    let title: String

    var body: some View {
        Text(title)
            .font(.caption.weight(.bold))
            .textCase(.uppercase)
            .tracking(0.6)
            .foregroundStyle(.secondary)
            .padding(.top, 4)
    }
}

struct GuidelineKeyValueRow: View {
    let key: String
    let value: String
    var isMonospaced: Bool = false

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(key)
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer(minLength: 8)
            Text(value)
                .font(isMonospaced ? .caption.monospaced().weight(.semibold) : .caption.weight(.semibold))
                .foregroundStyle(.primary)
                .multilineTextAlignment(.trailing)
        }
    }
}
