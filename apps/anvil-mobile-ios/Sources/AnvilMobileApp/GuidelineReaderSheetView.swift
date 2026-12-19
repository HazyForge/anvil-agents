import SwiftUI
import UIKit

/// Full-height modal document viewer used across the Guidelines tab for full `SKILL.md`
/// documents, verbatim System Prompts (with Override vs Canonical Baseline switching),
/// Context directives, and rendered Composed Prompt previews.
struct GuidelineReaderSheetView: View {
    let document: GuidelineReaderDocument
    let onRetrySkill: (String, String?) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var showRaw = false
    @State private var showAlternate = false
    @State private var copied = false

    private var displayedText: String {
        if showAlternate, let alt = document.alternateContent {
            return alt
        }
        return document.content
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if !document.badges.isEmpty {
                    ScrollView(.horizontal) {
                        HStack(spacing: 6) {
                            ForEach(document.badges) { badge in
                                GuidelineBadgePill(
                                    label: badge.label,
                                    tone: badge.tone,
                                    isMonospaced: badge.isMonospaced
                                )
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

                if document.isLoading {
                    Spacer()
                    VStack(spacing: 12) {
                        ProgressView()
                            .tint(.orange)
                        Text("Loading from Leader…")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                } else if let err = document.errorMessage {
                    ContentUnavailableView {
                        Label("Unable to Load Document", systemImage: "exclamationmark.triangle")
                    } description: {
                        Text(err)
                    } actions: {
                        if let skillName = document.retrySkillName {
                            Button("Retry") {
                                onRetrySkill(skillName, document.retrySkillSource)
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(.orange)
                        }
                    }
                } else if displayedText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    ContentUnavailableView(
                        "Empty Document",
                        systemImage: "doc.text",
                        description: Text("No content is available for this item.")
                    )
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 12) {
                            if !document.subtitle.isEmpty {
                                Text(document.subtitle)
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }

                            if showRaw || showAlternate {
                                ScrollView(.horizontal) {
                                    Text(displayedText)
                                        .font(.system(.footnote, design: .monospaced))
                                        .foregroundStyle(Color(red: 0.90, green: 0.93, blue: 0.98))
                                        .textSelection(.enabled)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                }
                                .padding(12)
                                .background(
                                    Color(red: 0.04, green: 0.05, blue: 0.085),
                                    in: RoundedRectangle(cornerRadius: 12)
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: 12)
                                        .stroke(Color.white.opacity(0.10), lineWidth: 1)
                                )
                            } else {
                                MarkdownContentView(content: displayedText)
                            }
                        }
                        .padding(14)
                    }
                }
            }
            .background(Color(red: 0.035, green: 0.048, blue: 0.072))
            .navigationTitle(document.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    if document.alternateContent != nil {
                        Button(showAlternate ? document.primaryToggleLabel : document.alternateToggleLabel) {
                            showAlternate.toggle()
                        }
                        .font(.caption.weight(.semibold))
                    } else if !document.isLoading && document.errorMessage == nil && !document.content.isEmpty {
                        Button(showRaw ? "Formatted" : "Raw") {
                            showRaw.toggle()
                        }
                        .font(.caption.weight(.semibold))
                    }
                }

                ToolbarItemGroup(placement: .topBarTrailing) {
                    if !document.isLoading && document.errorMessage == nil && !displayedText.isEmpty {
                        Button {
                            UIPasteboard.general.string = displayedText
                            copied = true
                            Task { @MainActor in
                                try? await Task.sleep(for: .seconds(1.5))
                                copied = false
                            }
                        } label: {
                            Image(systemName: copied ? "checkmark" : "doc.on.doc")
                                .foregroundStyle(copied ? .green : .orange)
                        }
                        .accessibilityLabel(copied ? "Copied" : "Copy document")
                    }

                    Button("Done") {
                        dismiss()
                    }
                    .fontWeight(.semibold)
                }
            }
        }
    }
}

struct GuidelineBadgePill: View {
    let label: String
    var tone: GuidelineReaderBadge.Tone = .neutral
    var isMonospaced: Bool = false

    var body: some View {
        Text(label)
            .font(isMonospaced ? .caption2.monospaced().weight(.semibold) : .caption2.weight(.bold))
            .foregroundStyle(foregroundColor)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(backgroundColor, in: Capsule())
            .lineLimit(1)
    }

    private var foregroundColor: Color {
        switch tone {
        case .neutral: return Color.secondary
        case .red: return Color(red: 0.99, green: 0.65, blue: 0.65)
        case .orange: return Color(red: 0.99, green: 0.73, blue: 0.45)
        case .cyan: return Color(red: 0.49, green: 0.83, blue: 0.99)
        case .purple: return Color(red: 0.85, green: 0.71, blue: 0.99)
        case .green: return Color(red: 0.53, green: 0.94, blue: 0.67)
        case .yellow: return Color(red: 0.99, green: 0.90, blue: 0.54)
        }
    }

    private var backgroundColor: Color {
        switch tone {
        case .neutral: return Color.white.opacity(0.08)
        case .red: return Color.red.opacity(0.22)
        case .orange: return Color.orange.opacity(0.22)
        case .cyan: return Color.cyan.opacity(0.18)
        case .purple: return Color.purple.opacity(0.22)
        case .green: return Color.green.opacity(0.20)
        case .yellow: return Color.yellow.opacity(0.20)
        }
    }
}
