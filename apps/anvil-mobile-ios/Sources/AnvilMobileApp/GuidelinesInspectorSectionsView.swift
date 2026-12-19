import SwiftUI

// MARK: - Section 3: Composition (Interactive Tap Chips)

struct GuidelineCompositionSectionView: View {
    let guidelines: GuidelinesStore

    var body: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                ForEach(GuidelineCompositionMode.allCases) { mode in
                    GuidelineTapChip(
                        label: mode.label,
                        isSelected: guidelines.compositionMode == mode,
                        accent: .cyan
                    ) {
                        guidelines.selectCompositionMode(mode)
                    }
                }
            }
        }
        .scrollIndicators(.hidden)

        VStack(alignment: .leading, spacing: 6) {
            GuidelineSectionHeader(title: "Target Role")
            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    ForEach(GuidelineCompositionTarget.allCases) { target in
                        GuidelineTapChip(
                            label: target.label,
                            isSelected: guidelines.compositionTarget == target,
                            accent: .orange
                        ) {
                            guidelines.selectCompositionTarget(target)
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)
        }

        if guidelines.compositionTarget.supportsHarnessSelection {
            VStack(alignment: .leading, spacing: 6) {
                GuidelineSectionHeader(title: "Harness")
                ScrollView(.horizontal) {
                    HStack(spacing: 8) {
                        ForEach(GuidelineCompositionHarness.allCases) { harness in
                            GuidelineTapChip(
                                label: harness.label,
                                isSelected: guidelines.compositionHarness == harness,
                                accent: .orange
                            ) {
                                guidelines.selectCompositionHarness(harness)
                            }
                        }
                    }
                }
                .scrollIndicators(.hidden)
            }
        }

        if let error = guidelines.compositionError {
            GuidelineErrorCard(message: error) {
                guidelines.loadComposition(force: true)
            }
        } else if guidelines.isLoadingComposition {
            GuidelineLoadingCard(message: "Computing composition on Leader…")
        } else {
            switch guidelines.compositionMode {
            case .preview:
                if let preview = guidelines.composedPreview {
                    ComposedPreviewContentView(preview: preview, guidelines: guidelines)
                } else {
                    GuidelineEmptyCard(message: "Tap a role or project chip to preview composed contexts.")
                }
            case .transparency:
                if let report = guidelines.compositionReport {
                    CompositionTransparencyContentView(report: report, guidelines: guidelines)
                } else {
                    GuidelineEmptyCard(message: "Tap a role or project chip to inspect context token breakdown.")
                }
            }
        }
    }
}

private struct ComposedPreviewContentView: View {
    let preview: MobileComposedContextsPreview
    let guidelines: GuidelinesStore
    @State private var showSkipped = false

    var body: some View {
        // Policy & Isolation summary card
        VStack(alignment: .leading, spacing: 8) {
            GuidelineBadgeRow(badges: isolationBadges)

            if let summary = preview.isolationSummary, !summary.isEmpty {
                Text(summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }

            if let hint = preview.projectLaunchHint, !hint.isEmpty {
                GuidelineKeyValueRow(key: "Launch Hint", value: hint, isMonospaced: true)
            }
        }
        .padding(12)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )

        // Active Contexts
        GuidelineSectionHeader(title: "Active Contexts (\(preview.active.count))")
        if preview.active.isEmpty {
            GuidelineEmptyCard(message: "No composable contexts active for this target.")
        } else {
            ForEach(preview.active, id: \.id) { ctx in
                ResolvedComposedContextCard(
                    context: ctx,
                    onInspect: {
                        let kindUpper = ctx.kind.isEmpty ? "LAW" : ctx.kind.uppercased()
                        var badges: [GuidelineReaderBadge] = [
                            GuidelineReaderBadge(
                                id: "kind",
                                label: kindUpper,
                                tone: GuidelinesStore.badgeTone(forContextKind: ctx.kind)
                            ),
                            GuidelineReaderBadge(id: "prio", label: "p=\(ctx.priority)", tone: .neutral, isMonospaced: true),
                            GuidelineReaderBadge(id: "id", label: ctx.id, tone: .neutral, isMonospaced: true),
                        ]
                        if !ctx.activationSource.isEmpty {
                            badges.append(GuidelineReaderBadge(id: "act", label: ctx.activationSource, tone: .cyan))
                        }
                        guidelines.openDocument(
                            GuidelineReaderDocument(
                                id: "resolved-\(ctx.id)",
                                title: ctx.name.isEmpty ? ctx.id : ctx.name,
                                subtitle: "\(kindUpper) · \(ctx.activationSource.isEmpty ? ctx.scope : ctx.activationSource) · p=\(ctx.priority)",
                                badges: badges,
                                content: ctx.directive,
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

        // Composed Skills
        GuidelineSectionHeader(title: "Composed Skills (\(preview.composedSkills.count))")
        if preview.composedSkills.isEmpty {
            GuidelineEmptyCard(message: "No skills explicitly composed for this target.")
        } else {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(preview.composedSkills, id: \.self) { ref in
                    Button {
                        guidelines.openSkill(name: ref.skill, source: nil)
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "doc.text")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.cyan)
                            Text(ref.skill)
                                .font(.subheadline.monospaced().weight(.semibold))
                                .foregroundStyle(.primary)
                            Spacer(minLength: 6)
                            Text(ref.sources.isEmpty ? "composed" : ref.sources.joined(separator: ", "))
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            Image(systemName: "chevron.right")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 12))
                        .overlay(
                            RoundedRectangle(cornerRadius: 12)
                                .stroke(Color.cyan.opacity(0.28), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
        }

        // Skipped Contexts
        if !preview.skipped.isEmpty {
            DisclosureGroup(isExpanded: $showSkipped) {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(preview.skipped, id: \.id) { skipped in
                        VStack(alignment: .leading, spacing: 2) {
                            HStack {
                                Text(skipped.name.isEmpty ? skipped.id : skipped.name)
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.primary)
                                Spacer()
                                GuidelineBadgePill(
                                    label: skipped.kind.uppercased(),
                                    tone: GuidelinesStore.badgeTone(forContextKind: skipped.kind)
                                )
                            }
                            if !skipped.reason.isEmpty {
                                Text(skipped.reason)
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .padding(.vertical, 4)
                    }
                }
                .padding(.top, 6)
            } label: {
                Text("Skipped Contexts (\(preview.skipped.count))")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.primary)
            }
            .tint(.orange)
            .padding(12)
            .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
            .overlay(
                RoundedRectangle(cornerRadius: 14)
                    .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
            )
        }

        // Repo Root AGENTS.md / CLAUDE.md
        if let repoRootPreview = preview.repoRootInstructionsPreview, !repoRootPreview.isEmpty {
            Button {
                guidelines.openDocument(
                    GuidelineReaderDocument(
                        id: "repo-root-instructions",
                        title: "Repo Root Instructions",
                        subtitle: "Injected under ContextPolicy::\(preview.contextPolicy)",
                        badges: [
                            GuidelineReaderBadge(id: "pol", label: "Policy: \(preview.contextPolicy)", tone: .cyan),
                        ],
                        content: repoRootPreview,
                        alternateContent: nil,
                        primaryToggleLabel: "Formatted",
                        alternateToggleLabel: "Raw",
                        isLoading: false,
                        errorMessage: nil,
                        retrySkillName: nil,
                        retrySkillSource: nil
                    )
                )
            } label: {
                Label("Inspect Repo Root AGENTS.md / CLAUDE.md", systemImage: "doc.plaintext")
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
            }
            .buttonStyle(.bordered)
            .tint(.cyan)
        }

        // Rendered Composed Prompt Markdown
        if !preview.promptMarkdown.isEmpty {
            Button {
                guidelines.openDocument(
                    GuidelineReaderDocument(
                        id: "composed-prompt-preview",
                        title: "Rendered Composed Contexts",
                        subtitle: "\(preview.targetRole)\(preview.projectId.map { " · \($0)" } ?? "")",
                        badges: [
                            GuidelineReaderBadge(id: "pol", label: "Policy: \(preview.contextPolicy)", tone: .green),
                            GuidelineReaderBadge(
                                id: "chars",
                                label: "\(preview.promptMarkdown.count.formatted()) chars",
                                tone: .neutral,
                                isMonospaced: true
                            ),
                        ],
                        content: preview.promptMarkdown,
                        alternateContent: nil,
                        primaryToggleLabel: "Formatted",
                        alternateToggleLabel: "Raw",
                        isLoading: false,
                        errorMessage: nil,
                        retrySkillName: nil,
                        retrySkillSource: nil
                    )
                )
            } label: {
                Label(
                    "View Rendered Composed Prompt (\(preview.promptMarkdown.count.formatted()) chars)",
                    systemImage: "doc.richtext"
                )
                .font(.subheadline.weight(.semibold))
                .frame(maxWidth: .infinity)
                .padding(.vertical, 10)
            }
            .buttonStyle(.borderedProminent)
            .tint(.orange)
        }
    }

    private var isolationBadges: [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "policy",
                label: "Policy: \(preview.contextPolicy.isEmpty ? "strict" : preview.contextPolicy)",
                tone: preview.contextPolicy.lowercased() == "strict" ? .green : .yellow
            ),
        ]
        if preview.hasGuardrails {
            result.append(GuidelineReaderBadge(id: "guardrails", label: "Guardrails Active", tone: .red))
        }
        if preview.hasLaws {
            result.append(GuidelineReaderBadge(id: "laws", label: "Laws Active", tone: .orange))
        }
        if preview.repoRootInstructionsPresent {
            result.append(GuidelineReaderBadge(id: "reporoot", label: "Repo Root AGENTS.md", tone: .cyan))
        }
        if let harness = preview.targetHarness, !harness.isEmpty {
            result.append(GuidelineReaderBadge(id: "harness", label: "harness:\(harness)", tone: .neutral, isMonospaced: true))
        }
        return result
    }
}

private struct ResolvedComposedContextCard: View {
    let context: MobileResolvedComposedContext
    let onInspect: () -> Void
    let onOpenSkill: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button(action: onInspect) {
                VStack(alignment: .leading, spacing: 6) {
                    GuidelineBadgeRow(badges: [
                        GuidelineReaderBadge(
                            id: "kind",
                            label: (context.kind.isEmpty ? "law" : context.kind).uppercased(),
                            tone: GuidelinesStore.badgeTone(forContextKind: context.kind)
                        ),
                        GuidelineReaderBadge(id: "prio", label: "p=\(context.priority)", tone: .neutral, isMonospaced: true),
                        GuidelineReaderBadge(
                            id: "src",
                            label: context.activationSource.isEmpty ? context.scope : context.activationSource,
                            tone: .neutral
                        ),
                    ])

                    Text(context.name.isEmpty ? context.id : context.name)
                        .font(.headline)
                        .foregroundStyle(.primary)
                        .frame(maxWidth: .infinity, alignment: .leading)

                    if !context.directive.isEmpty {
                        Text(context.directive)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(3)
                            .frame(maxWidth: .infinity, alignment: .leading)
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
    }
}

private struct CompositionTransparencyContentView: View {
    let report: MobileContextCompositionReport
    let guidelines: GuidelinesStore

    @State private var showInstructions = true
    @State private var showSkills = true
    @State private var showKb = false
    @State private var showHistory = false
    @State private var showConversations = false
    @State private var showExcluded = false

    var body: some View {
        let tb = report.tokenBreakdown

        VStack(alignment: .leading, spacing: 10) {
            GuidelineBadgeRow(badges: summaryBadges(for: tb))

            TokenBreakdownBarView(breakdown: tb)

            GuidelineBadgeRow(badges: [
                GuidelineReaderBadge(id: "inst", label: "Instructions: \(tb.instructionsTokens.formatted())", tone: .orange),
                GuidelineReaderBadge(id: "sk", label: "Skills: \(tb.skillsTokens.formatted())", tone: .cyan),
                GuidelineReaderBadge(id: "kb", label: "KB: \(tb.kbTokens.formatted())", tone: .green),
                GuidelineReaderBadge(id: "hist", label: "History: \(tb.projectHistoryTokens.formatted())", tone: .purple),
                GuidelineReaderBadge(id: "conv", label: "Chats: \(tb.conversationsTokens.formatted())", tone: .yellow),
            ])
        }
        .padding(12)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )

        if !report.activeInstructions.isEmpty {
            CompositionBucketDisclosure(
                title: "Active Instructions",
                items: report.activeInstructions,
                isExpanded: $showInstructions,
                onInspect: inspectSelectionItem
            )
        }
        if !report.selectedSkills.isEmpty {
            CompositionBucketDisclosure(
                title: "Selected Skills",
                items: report.selectedSkills,
                isExpanded: $showSkills,
                onInspect: inspectSelectionItem
            )
        }
        if !report.includedKbDocs.isEmpty {
            CompositionBucketDisclosure(
                title: "Included KB Docs",
                items: report.includedKbDocs,
                isExpanded: $showKb,
                onInspect: inspectSelectionItem
            )
        }
        if !report.projectHistory.isEmpty {
            CompositionBucketDisclosure(
                title: "Project History",
                items: report.projectHistory,
                isExpanded: $showHistory,
                onInspect: inspectSelectionItem
            )
        }
        if !report.relevantConversations.isEmpty {
            CompositionBucketDisclosure(
                title: "Relevant Conversations",
                items: report.relevantConversations,
                isExpanded: $showConversations,
                onInspect: inspectSelectionItem
            )
        }

        if !report.excludedContext.isEmpty {
            DisclosureGroup(isExpanded: $showExcluded) {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(report.excludedContext, id: \.id) { ex in
                        VStack(alignment: .leading, spacing: 2) {
                            HStack {
                                Text(ex.title.isEmpty ? ex.id : ex.title)
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.primary)
                                Spacer()
                                GuidelineBadgePill(
                                    label: "~\(ex.estimatedTokens.formatted()) tok",
                                    tone: .neutral,
                                    isMonospaced: true
                                )
                            }
                            if !ex.exclusionReason.isEmpty {
                                Text(ex.exclusionReason)
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .padding(.vertical, 3)
                    }
                }
                .padding(.top, 6)
            } label: {
                Text("Excluded Context (\(report.excludedContext.count))")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.primary)
            }
            .tint(.orange)
            .padding(12)
            .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
            .overlay(
                RoundedRectangle(cornerRadius: 14)
                    .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
            )
        }

        if !report.composedPromptPreview.isEmpty {
            Button {
                guidelines.openDocument(
                    GuidelineReaderDocument(
                        id: "composition-report-preview",
                        title: "Composed Prompt Preview",
                        subtitle: "\(report.targetRole)\(report.projectId.map { " · \($0)" } ?? "")",
                        badges: [
                            GuidelineReaderBadge(id: "pol", label: "Policy: \(report.contextPolicy)", tone: .green),
                            GuidelineReaderBadge(
                                id: "tot",
                                label: "~\(report.tokenBreakdown.totalEstimatedTokens.formatted()) tok",
                                tone: .neutral,
                                isMonospaced: true
                            ),
                        ],
                        content: report.composedPromptPreview,
                        alternateContent: nil,
                        primaryToggleLabel: "Formatted",
                        alternateToggleLabel: "Raw",
                        isLoading: false,
                        errorMessage: nil,
                        retrySkillName: nil,
                        retrySkillSource: nil
                    )
                )
            } label: {
                Label("View Full Composed Prompt Preview", systemImage: "doc.richtext")
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
            }
            .buttonStyle(.borderedProminent)
            .tint(.orange)
        }
    }

    private func summaryBadges(for tb: MobileContextTokenBreakdown) -> [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "pol",
                label: "Policy: \(report.contextPolicy.isEmpty ? "strict" : report.contextPolicy)",
                tone: .green
            ),
            GuidelineReaderBadge(
                id: "tot",
                label: "Total ~\(tb.totalEstimatedTokens.formatted()) tok",
                tone: .neutral,
                isMonospaced: true
            ),
            GuidelineReaderBadge(
                id: "exc",
                label: "Excluded ~\(tb.excludedEstimatedTokens.formatted()) tok",
                tone: .neutral,
                isMonospaced: true
            ),
        ]
        if report.stablePrefixEstimatedTokens > 0 {
            result.append(
                GuidelineReaderBadge(
                    id: "pref",
                    label: "Prefix ~\(report.stablePrefixEstimatedTokens.formatted()) tok",
                    tone: .neutral,
                    isMonospaced: true
                )
            )
        }
        if report.toolSchemaEstimatedTokens > 0 {
            result.append(
                GuidelineReaderBadge(
                    id: "tools",
                    label: "Tools ~\(report.toolSchemaEstimatedTokens.formatted()) tok",
                    tone: .neutral,
                    isMonospaced: true
                )
            )
        }
        return result
    }

    private func inspectSelectionItem(_ item: MobileContextSelectionItem) {
        var badges: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "tok",
                label: "~\(item.estimatedTokens.formatted()) tok · \(item.chars.formatted()) chars",
                tone: .neutral,
                isMonospaced: true
            ),
        ]
        if let origin = item.originLabel, !origin.isEmpty {
            badges.append(GuidelineReaderBadge(id: "org", label: origin, tone: .cyan))
        }
        if let chan = item.injectionChannel, !chan.isEmpty {
            badges.append(GuidelineReaderBadge(id: "chan", label: chan, tone: .neutral, isMonospaced: true))
        }
        if let node = item.sourceNodeId, !node.isEmpty {
            badges.append(GuidelineReaderBadge(id: "node", label: node, tone: .neutral, isMonospaced: true))
        }

        let bodyText = item.fullContent ?? item.preview ?? item.selectionReason
        guidelines.openDocument(
            GuidelineReaderDocument(
                id: "sel-\(item.id)",
                title: item.title.isEmpty ? item.id : item.title,
                subtitle: item.originLocation ?? (item.source.isEmpty ? item.selectionReason : item.source),
                badges: badges,
                content: bodyText,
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

private struct TokenBreakdownBarView: View {
    let breakdown: MobileContextTokenBreakdown

    var body: some View {
        let total = max(
            Double(
                breakdown.instructionsTokens
                    + breakdown.skillsTokens
                    + breakdown.kbTokens
                    + breakdown.projectHistoryTokens
                    + breakdown.conversationsTokens
            ),
            1.0
        )

        GeometryReader { proxy in
            HStack(spacing: 1) {
                segment(value: breakdown.instructionsTokens, total: total, width: proxy.size.width, color: .orange)
                segment(value: breakdown.skillsTokens, total: total, width: proxy.size.width, color: .cyan)
                segment(value: breakdown.kbTokens, total: total, width: proxy.size.width, color: .green)
                segment(value: breakdown.projectHistoryTokens, total: total, width: proxy.size.width, color: .purple)
                segment(value: breakdown.conversationsTokens, total: total, width: proxy.size.width, color: .yellow)
            }
        }
        .frame(height: 10)
        .background(Color.white.opacity(0.08))
        .clipShape(Capsule())
    }

    @ViewBuilder
    private func segment(value: UInt64, total: Double, width: CGFloat, color: Color) -> some View {
        if value > 0 {
            let fraction = CGFloat(Double(value) / total)
            Rectangle()
                .fill(color)
                .frame(width: max(3, width * fraction))
        }
    }
}

private struct CompositionBucketDisclosure: View {
    let title: String
    let items: [MobileContextSelectionItem]
    @Binding var isExpanded: Bool
    let onInspect: (MobileContextSelectionItem) -> Void

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(items, id: \.id) { item in
                    Button {
                        onInspect(item)
                    } label: {
                        VStack(alignment: .leading, spacing: 5) {
                            GuidelineBadgeRow(badges: itemBadges(item))
                            Text(item.title.isEmpty ? item.id : item.title)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(.primary)
                                .frame(maxWidth: .infinity, alignment: .leading)
                            if !item.selectionReason.isEmpty {
                                Text(item.selectionReason)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                        .padding(10)
                        .background(Color.white.opacity(0.04), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(Color.white.opacity(0.07), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.top, 8)
        } label: {
            Text("\(title) (\(items.count))")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.primary)
        }
        .tint(.orange)
        .padding(12)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )
    }

    private func itemBadges(_ item: MobileContextSelectionItem) -> [GuidelineReaderBadge] {
        var badges: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "tok",
                label: "~\(item.estimatedTokens.formatted()) tok",
                tone: .neutral,
                isMonospaced: true
            ),
        ]
        if let origin = item.originLabel, !origin.isEmpty {
            badges.append(GuidelineReaderBadge(id: "origin", label: origin, tone: .cyan))
        }
        if let channel = item.injectionChannel, !channel.isEmpty {
            badges.append(GuidelineReaderBadge(id: "chan", label: channel, tone: .neutral, isMonospaced: true))
        }
        return badges
    }
}

// MARK: - Section 4: Skills (Catalog + SKILL.md Body Viewer)

struct GuidelineSkillsSectionView: View {
    @Bindable var guidelines: GuidelinesStore

    var body: some View {
        GuidelineInfoBanner(
            icon: "folder.badge.gearshape",
            text: skillsScopeNotice,
            tone: .cyan
        )

        if let error = guidelines.skillsError {
            GuidelineErrorCard(message: error) {
                guidelines.loadSkills(force: true)
            }
        } else if guidelines.isLoadingSkills && !guidelines.hasLoadedSkills {
            GuidelineLoadingCard(message: "Loading skills from Leader filesystem…")
        } else {
            GuidelineSearchField(
                placeholder: "Search skills by name, description, source…",
                text: $guidelines.skillsSearch
            )

            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    GuidelineTapChip(
                        label: "All (\(guidelines.skills.count))",
                        isSelected: guidelines.skillsSourceFilter == "all",
                        accent: .orange
                    ) {
                        guidelines.skillsSourceFilter = "all"
                    }

                    ForEach(guidelines.skillSourceBuckets) { bucket in
                        GuidelineTapChip(
                            label: "\(bucket.source) (\(bucket.count))",
                            isSelected: guidelines.skillsSourceFilter == bucket.source,
                            accent: .orange
                        ) {
                            guidelines.skillsSourceFilter = bucket.source
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)

            let filtered = guidelines.filteredSkills
            if filtered.isEmpty {
                GuidelineEmptyCard(message: "No skills match this filter.")
            } else {
                ForEach(filtered, id: \.self) { skill in
                    Button {
                        guidelines.openSkill(name: skill.name, source: skill.source)
                    } label: {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 8) {
                                Text(skill.name)
                                    .font(.headline.monospaced())
                                    .foregroundStyle(.primary)
                                Spacer(minLength: 6)
                                GuidelineBadgePill(label: "SKILL.md", tone: .cyan, isMonospaced: true)
                            }

                            GuidelineBadgeRow(badges: skillBadges(for: skill))

                            if !skill.description.isEmpty {
                                Text(skill.description)
                                    .font(.subheadline)
                                    .foregroundStyle(.secondary)
                                    .frame(maxWidth: .infinity, alignment: .leading)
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
        }
    }

    private var skillsScopeNotice: String {
        if let projectId = guidelines.selectedProjectId, !projectId.isEmpty {
            return "Showing Leader-filesystem + workspace skills for \(projectId). Tap any skill to inspect its full SKILL.md."
        }
        return "Showing global Leader-filesystem skills. Pick a project chip above to include repo-local skills."
    }

    private func skillBadges(for skill: MobileAvailableSkill) -> [GuidelineReaderBadge] {
        var badges: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(id: "src", label: skill.source.isEmpty ? "skill" : skill.source, tone: .cyan),
        ]
        if !skill.path.isEmpty {
            badges.append(GuidelineReaderBadge(id: "path", label: skill.path, tone: .neutral, isMonospaced: true))
        }
        return badges
    }
}

// MARK: - Section 5: Policies (Consolidated Read-Only Runtime & Project Policies)

struct GuidelinePoliciesSectionView: View {
    let guidelines: GuidelinesStore

    var body: some View {
        GuidelineInfoBanner(
            icon: "checkmark.shield",
            text: "Read-only cluster, ops, runtime, and project policy view served from Leader via /v1/rpc.",
            tone: .cyan
        )

        if let error = guidelines.policiesError {
            GuidelineErrorCard(message: error) {
                guidelines.loadPolicies(force: true)
            }
        } else if guidelines.isLoadingPolicies && guidelines.policies == nil {
            GuidelineLoadingCard(message: "Loading runtime policies from Leader…")
        } else if let policies = guidelines.policies {
            // 1. Cluster & Failover
            PolicyGroupCard(title: "Cluster & Failover", icon: "server.rack") {
                GuidelineKeyValueRow(
                    key: "Leader Node",
                    value: policies.leaderNodeLabel.isEmpty ? policies.leaderNodeId : policies.leaderNodeLabel,
                    isMonospaced: true
                )
                GuidelineKeyValueRow(key: "Failover Policy", value: policies.failoverPolicy, isMonospaced: true)
                GuidelineKeyValueRow(key: "Cluster Health", value: policies.clusterHealth, isMonospaced: true)
            }

            // 2. Ops Code Execution Policy
            PolicyGroupCard(title: "Ops Code Execution", icon: "terminal") {
                GuidelineKeyValueRow(key: "Mode", value: policies.opsPolicy.mode, isMonospaced: true)
                GuidelineKeyValueRow(
                    key: "Remote Cluster Token",
                    value: policies.opsPolicy.requireClusterTokenForRemote ? "Required" : "Optional"
                )
                GuidelineKeyValueRow(
                    key: "Default / Max Timeout",
                    value: "\(policies.opsPolicy.defaultTimeoutSecs)s / \(policies.opsPolicy.maxTimeoutSecs)s",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Max Output",
                    value: GuidelinesStore.formatByteCount(policies.opsPolicy.maxOutputBytes),
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Max Concurrent",
                    value: "\(policies.opsPolicy.maxConcurrent)",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Custom Authorizer",
                    value: policies.opsPolicy.customAuthorizerAttached ? "Attached" : "Default"
                )

                if !policies.opsPolicy.allowedLanguages.isEmpty {
                    GuidelineBadgeRow(
                        badges: GuidelineHelpers.uniqueStrings(policies.opsPolicy.allowedLanguages).map {
                            GuidelineReaderBadge(id: "lang-\($0)", label: "allow:\($0)", tone: .green, isMonospaced: true)
                        }
                    )
                }

                if !policies.opsPolicy.availableInterpreters.isEmpty {
                    GuidelineBadgeRow(
                        badges: GuidelineHelpers.uniqueStrings(policies.opsPolicy.availableInterpreters).map {
                            GuidelineReaderBadge(id: "interp-\($0)", label: $0, tone: .cyan, isMonospaced: true)
                        }
                    )
                }
            }

            // 3. Cluster Auto-Update Policy (optional)
            if let update = policies.clusterUpdatePolicy {
                PolicyGroupCard(title: "Cluster Auto-Update", icon: "arrow.triangle.2.circlepath") {
                    GuidelineKeyValueRow(key: "Auto-Update", value: update.autoUpdateEnabled ? "Enabled" : "Disabled")
                    GuidelineKeyValueRow(key: "Drain Timeout", value: "\(update.drainTimeoutSecs)s", isMonospaced: true)
                    GuidelineKeyValueRow(
                        key: "Health Verify Timeout",
                        value: "\(update.healthVerifyTimeoutSecs)s",
                        isMonospaced: true
                    )
                    GuidelineKeyValueRow(
                        key: "Max Concurrent Peers",
                        value: "\(update.maxConcurrentPeers)",
                        isMonospaced: true
                    )
                    GuidelineKeyValueRow(
                        key: "Failure Cooldown",
                        value: "\(update.cooldownAfterFailureSecs)s",
                        isMonospaced: true
                    )
                    GuidelineKeyValueRow(key: "Allow Downgrade", value: update.allowDowngrade ? "Yes" : "No")
                }
            }

            // 4. Goal Director & Quota Pacing
            PolicyGroupCard(title: "Goal Director & Quota Pacing", icon: "gauge.with.dots.needle.67percent") {
                GuidelineKeyValueRow(key: "Status", value: policies.goalDirector.enabled ? "Enabled" : "Disabled")
                GuidelineKeyValueRow(key: "Pacing Mode", value: policies.goalDirector.pacingMode, isMonospaced: true)
                GuidelineKeyValueRow(
                    key: "Reserve Floor / Final",
                    value: String(
                        format: "%.0f%% / %.0f%%",
                        policies.goalDirector.reserveFloorPercent,
                        policies.goalDirector.finalReserveFloorPercent
                    ),
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Veto / Eval / Idle Grace",
                    value: "\(policies.goalDirector.vetoWindowSecs)s / \(policies.goalDirector.evaluationIntervalSecs)s / \(policies.goalDirector.idleGraceSecs)s",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Max Concurrent Goals",
                    value: "\(policies.goalDirector.maxConcurrentGoalRuns)",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Allow Busy Projects",
                    value: policies.goalDirector.allowBusyProjects ? "Yes" : "No"
                )
                GuidelineKeyValueRow(
                    key: "Cram Window / Ramp",
                    value: "\(policies.goalDirector.cramWindowHours)h · \(String(format: "%.2f", policies.goalDirector.rampSpeedMultiplier))x",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Entropy Ceiling",
                    value: policies.goalDirector.entropyCeiling,
                    isMonospaced: true
                )
                if let last = policies.goalDirector.lastDecisionSummary, !last.isEmpty {
                    Text(last)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .padding(.top, 2)
                }
            }

            // 5. Inbox Steward
            PolicyGroupCard(title: "Inbox Steward", icon: "tray.full") {
                GuidelineKeyValueRow(key: "Status", value: policies.inboxSteward.enabled ? "Enabled" : "Disabled")
                GuidelineKeyValueRow(
                    key: "Min Sweep Interval",
                    value: "\(policies.inboxSteward.minSweepIntervalSecs)s",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Coalesce Window",
                    value: "\(policies.inboxSteward.coalesceWindowMs)ms",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Max Entries / Pass",
                    value: "\(policies.inboxSteward.maxEntriesPerPass)",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Auto-Approve Reviews",
                    value: policies.inboxSteward.allowAutoApproveReviews ? "Allowed" : "Manual Only"
                )
                GuidelineKeyValueRow(
                    key: "Topic Re-ask Cooldown",
                    value: "\(policies.inboxSteward.topicReaskCooldownHours)h",
                    isMonospaced: true
                )
                if let model = policies.inboxSteward.preTriageModel, !model.isEmpty {
                    GuidelineKeyValueRow(key: "Pre-Triage Model", value: model, isMonospaced: true)
                }
            }

            // 6. Message Burst & Checkpoint
            PolicyGroupCard(title: "Message Burst & Checkpoint", icon: "bolt.horizontal") {
                GuidelineKeyValueRow(key: "Quiet Window", value: "\(policies.burstConfig.quietWindowMs)ms", isMonospaced: true)
                GuidelineKeyValueRow(key: "Max Window", value: "\(policies.burstConfig.maxWindowMs)ms", isMonospaced: true)
                GuidelineKeyValueRow(key: "Max Messages", value: "\(policies.burstConfig.maxMessages)", isMonospaced: true)
                GuidelineKeyValueRow(
                    key: "Checkpoint Interval",
                    value: "\(policies.burstConfig.checkpointIntervalSecs)s",
                    isMonospaced: true
                )
            }

            // 7. Telemetry Watchdog
            PolicyGroupCard(title: "Telemetry Watchdog", icon: "waveform.path.ecg") {
                GuidelineKeyValueRow(key: "Status", value: policies.telemetryWatch.enabled ? "Enabled" : "Disabled")
                GuidelineKeyValueRow(
                    key: "Resource / Quota Poll",
                    value: "\(policies.telemetryWatch.resourcePollSecs)s / \(policies.telemetryWatch.quotaPollSecs)s",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Warn Quota / Disk Free",
                    value: String(
                        format: "<%.0f%% / <%.0f%%",
                        policies.telemetryWatch.quotaRemainingWarnPercent,
                        policies.telemetryWatch.diskFreeWarnPercent
                    ),
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Warn RAM / CPU Used",
                    value: String(
                        format: ">%.0f%% / >%.0f%%",
                        policies.telemetryWatch.memUsedWarnPercent,
                        policies.telemetryWatch.cpuUsedWarnPercent
                    ),
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Samples / Cooldown",
                    value: "\(policies.telemetryWatch.consecutiveSamplesRequired)x · \(policies.telemetryWatch.cooldownSecs)s",
                    isMonospaced: true
                )
                GuidelineKeyValueRow(
                    key: "Auto Disk Cleanup",
                    value: policies.telemetryWatch.diskCleanupOnLowDisk ? "Enabled" : "Disabled"
                )
            }

            // 8. Per-Project Policies
            if !policies.projects.isEmpty {
                GuidelineSectionHeader(title: "Project Policies (\(policies.projects.count))")
                ForEach(policies.projects, id: \.projectId) { project in
                    ProjectPolicyCard(project: project) { skillName in
                        guidelines.openSkill(name: skillName, source: nil)
                    }
                }
            }
        }
    }
}

private struct PolicyGroupCard<Content: View>: View {
    let title: String
    let icon: String
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(title, systemImage: icon)
                .font(.subheadline.weight(.bold))
                .foregroundStyle(.primary)

            Divider().overlay(Color.white.opacity(0.08))

            content
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )
    }
}

private struct ProjectPolicyCard: View {
    let project: MobileProjectPolicySummary
    let onOpenSkill: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Text(project.projectName.isEmpty ? project.projectId : project.projectName)
                    .font(.headline)
                    .foregroundStyle(.primary)
                Spacer(minLength: 6)
                if let rank = project.focusRank {
                    GuidelineBadgePill(label: "Focus #\(rank)", tone: .orange, isMonospaced: true)
                }
            }

            GuidelineBadgeRow(badges: statusBadges)

            if !project.isolationSummary.isEmpty {
                Text(project.isolationSummary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            GuidelineKeyValueRow(
                key: "Harness / Model",
                value: "\(project.preferredHarness) · \(project.preferredModel)",
                isMonospaced: true
            )
            if let minTier = project.codingMinTier, !minTier.isEmpty {
                GuidelineKeyValueRow(key: "Coding Min Tier", value: minTier, isMonospaced: true)
            }
            GuidelineKeyValueRow(
                key: "Worktree Budget",
                value: "\(project.desiredWorktreeLimit)",
                isMonospaced: true
            )

            if !project.attachedContexts.isEmpty {
                GuidelineBadgeRow(
                    badges: GuidelineHelpers.uniqueStrings(project.attachedContexts).map {
                        GuidelineReaderBadge(id: "att-\($0)", label: "+\($0)", tone: .green, isMonospaced: true)
                    }
                )
            }

            if !project.disabledContexts.isEmpty {
                GuidelineBadgeRow(
                    badges: GuidelineHelpers.uniqueStrings(project.disabledContexts).map {
                        GuidelineReaderBadge(id: "dis-\($0)", label: "-\($0)", tone: .red, isMonospaced: true)
                    }
                )
            }

            if !project.defaultSkills.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(GuidelineHelpers.uniqueStrings(project.defaultSkills), id: \.self) { skill in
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
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(GuidelineTheme.cardBackground, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(GuidelineTheme.cardBorder, lineWidth: 1)
        )
    }

    private var statusBadges: [GuidelineReaderBadge] {
        var result: [GuidelineReaderBadge] = [
            GuidelineReaderBadge(
                id: "pol",
                label: "Policy: \(project.contextPolicy)",
                tone: project.contextPolicy.lowercased() == "strict" ? .green : .yellow
            ),
        ]
        if project.strictModelLock {
            result.append(GuidelineReaderBadge(id: "lock", label: "Strict Model Lock", tone: .orange))
        }
        if project.nonCodingFlexible {
            result.append(GuidelineReaderBadge(id: "flex", label: "Non-Coding Flex", tone: .cyan))
        }
        if project.machineLocked {
            result.append(GuidelineReaderBadge(id: "mach", label: "Machine Locked", tone: .purple))
        }
        if project.builderPaused {
            result.append(GuidelineReaderBadge(id: "paused", label: "Builders Paused", tone: .red))
        }
        return result
    }
}
