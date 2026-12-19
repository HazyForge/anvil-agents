import SwiftUI
import UIKit

// MARK: - Block-Level Markdown AST (Pure Swift, Sendable, Testable)

struct MarkdownListItem: Identifiable, Equatable, Sendable {
    enum Marker: Equatable, Sendable {
        case bullet
        case ordered(String)
        case task(checked: Bool)
    }

    let id: String
    let indentLevel: Int
    let marker: Marker
    let text: String
}

struct MarkdownTableCell: Identifiable, Equatable, Sendable {
    let id: String
    let text: String
}

struct MarkdownTableRow: Identifiable, Equatable, Sendable {
    let id: String
    let rowIndex: Int
    let cells: [MarkdownTableCell]
}

struct MarkdownTableData: Equatable, Sendable {
    let headers: [MarkdownTableCell]
    let rows: [MarkdownTableRow]
}

enum MarkdownBlockKind: Equatable, Sendable {
    case heading(level: Int, text: String)
    case paragraph(text: String)
    case codeBlock(language: String?, code: String, isClosed: Bool)
    case list(items: [MarkdownListItem])
    case blockquote(text: String)
    case table(MarkdownTableData)
    case thematicBreak
}

struct MarkdownBlock: Identifiable, Equatable, Sendable {
    let id: String
    let kind: MarkdownBlockKind
}

/// Linear-time, Swift 6 `Sendable` block Markdown parser supporting headings, fenced code blocks
/// (including unclosed live-streaming fences), nested ordered/unordered/task lists, blockquotes,
/// horizontal rules, GFM pipe tables, and paragraphs.
enum MarkdownBlockParser {
    static func parse(_ raw: String) -> [MarkdownBlock] {
        let normalized = raw
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        let lines = normalized.components(separatedBy: "\n")
        var blocks: [MarkdownBlock] = []
        var index = 0

        while index < lines.count {
            let line = lines[index]
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            if trimmed.isEmpty {
                index += 1
                continue
            }

            // 1. Fenced code block (``` or ~~~), resilient to unclosed streaming fences.
            if let fence = parseFenceOpen(line) {
                var codeLines: [String] = []
                var closed = false
                index += 1
                while index < lines.count {
                    if isFenceClose(lines[index], char: fence.char, minCount: fence.count) {
                        closed = true
                        index += 1
                        break
                    }
                    codeLines.append(lines[index])
                    index += 1
                }
                let code = codeLines.joined(separator: "\n")
                blocks.append(
                    MarkdownBlock(
                        id: "b-\(blocks.count)-code",
                        kind: .codeBlock(language: fence.language, code: code, isClosed: closed)
                    )
                )
                continue
            }

            // 2. Horizontal rule (---, ***, ___) — evaluated before unordered list markers.
            if isThematicBreak(line) {
                blocks.append(MarkdownBlock(id: "b-\(blocks.count)-hr", kind: .thematicBreak))
                index += 1
                continue
            }

            // 3. ATX Heading (# .. ######).
            if let heading = parseHeading(line) {
                blocks.append(
                    MarkdownBlock(
                        id: "b-\(blocks.count)-h\(heading.level)",
                        kind: .heading(level: heading.level, text: heading.text)
                    )
                )
                index += 1
                continue
            }

            // 4. Blockquote (> ...).
            if parseBlockquoteLine(line) != nil {
                var quoteLines: [String] = []
                while index < lines.count, let stripped = parseBlockquoteLine(lines[index]) {
                    quoteLines.append(stripped)
                    index += 1
                }
                let joined = quoteLines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
                if !joined.isEmpty {
                    blocks.append(
                        MarkdownBlock(
                            id: "b-\(blocks.count)-quote",
                            kind: .blockquote(text: joined)
                        )
                    )
                }
                continue
            }

            // 5. GFM Pipe Table (header row + separator row + 0+ body rows).
            if index + 1 < lines.count,
               let headerCells = parsePipeRow(line),
               !headerCells.isEmpty,
               isTableSeparatorRow(lines[index + 1], expectedColumns: headerCells.count) {
                let blockIdx = blocks.count
                let headers = headerCells.enumerated().map { colIdx, text in
                    MarkdownTableCell(id: "t-\(blockIdx)-h-\(colIdx)", text: text)
                }
                index += 2
                var rows: [MarkdownTableRow] = []
                while index < lines.count {
                    let rowLine = lines[index]
                    if rowLine.trimmingCharacters(in: .whitespaces).isEmpty {
                        break
                    }
                    if parseFenceOpen(rowLine) != nil || parseHeading(rowLine) != nil {
                        break
                    }
                    guard let rawCells = parsePipeRow(rowLine), !rawCells.isEmpty else {
                        break
                    }
                    var padded = rawCells
                    while padded.count < headers.count {
                        padded.append("")
                    }
                    if padded.count > headers.count {
                        padded = Array(padded.prefix(headers.count))
                    }
                    let rowIdx = rows.count
                    let cells = padded.enumerated().map { colIdx, text in
                        MarkdownTableCell(id: "t-\(blockIdx)-r\(rowIdx)-c\(colIdx)", text: text)
                    }
                    rows.append(MarkdownTableRow(id: "t-\(blockIdx)-r\(rowIdx)", rowIndex: rowIdx, cells: cells))
                    index += 1
                }
                blocks.append(
                    MarkdownBlock(
                        id: "b-\(blockIdx)-table",
                        kind: .table(MarkdownTableData(headers: headers, rows: rows))
                    )
                )
                continue
            }

            // 6. Unordered, task, or ordered list (with nested indentation & continuation lines).
            if parseListItem(line) != nil {
                let blockIdx = blocks.count
                var items: [MarkdownListItem] = []
                while index < lines.count {
                    let cur = lines[index]
                    if cur.trimmingCharacters(in: .whitespaces).isEmpty {
                        break
                    }
                    if isThematicBreak(cur) || parseFenceOpen(cur) != nil || parseHeading(cur) != nil {
                        break
                    }
                    if let parsed = parseListItem(cur) {
                        items.append(
                            MarkdownListItem(
                                id: "l-\(blockIdx)-i\(items.count)",
                                indentLevel: parsed.indentLevel,
                                marker: parsed.marker,
                                text: parsed.text
                            )
                        )
                        index += 1
                    } else if !items.isEmpty && (cur.hasPrefix("  ") || cur.hasPrefix("\t")) {
                        // Indented continuation line belonging to previous list item.
                        let cont = cur.trimmingCharacters(in: .whitespaces)
                        let prev = items.removeLast()
                        items.append(
                            MarkdownListItem(
                                id: prev.id,
                                indentLevel: prev.indentLevel,
                                marker: prev.marker,
                                text: prev.text + "\n" + cont
                            )
                        )
                        index += 1
                    } else {
                        break
                    }
                }
                if !items.isEmpty {
                    blocks.append(
                        MarkdownBlock(
                            id: "b-\(blockIdx)-list",
                            kind: .list(items: items)
                        )
                    )
                }
                continue
            }

            // 7. Paragraph — coalesce until blank line or next block construct.
            var paraLines: [String] = []
            while index < lines.count {
                let cur = lines[index]
                if cur.trimmingCharacters(in: .whitespaces).isEmpty {
                    break
                }
                if !paraLines.isEmpty {
                    if parseFenceOpen(cur) != nil
                        || isThematicBreak(cur)
                        || parseHeading(cur) != nil
                        || parseBlockquoteLine(cur) != nil
                        || parseListItem(cur) != nil {
                        break
                    }
                    if index + 1 < lines.count,
                       let headerCells = parsePipeRow(cur),
                       !headerCells.isEmpty,
                       isTableSeparatorRow(lines[index + 1], expectedColumns: headerCells.count) {
                        break
                    }
                }
                paraLines.append(cur)
                index += 1
            }
            let paragraphText = paraLines.joined(separator: "\n")
            if !paragraphText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                blocks.append(
                    MarkdownBlock(
                        id: "b-\(blocks.count)-p",
                        kind: .paragraph(text: paragraphText)
                    )
                )
            }
        }

        return blocks
    }

    // MARK: - Line Recognizers

    private static func leadingSpaceCount(_ line: String) -> Int {
        var count = 0
        for ch in line {
            if ch == " " {
                count += 1
            } else if ch == "\t" {
                count += 4
            } else {
                break
            }
        }
        return count
    }

    private static func dropLeadingWhitespace(_ line: String, maxSpaces: Int) -> Substring {
        var idx = line.startIndex
        var consumed = 0
        while idx < line.endIndex && consumed < maxSpaces {
            let ch = line[idx]
            if ch == " " {
                consumed += 1
                idx = line.index(after: idx)
            } else {
                break
            }
        }
        return line[idx...]
    }

    private static func parseFenceOpen(_ line: String) -> (char: Character, count: Int, language: String?)? {
        let rest = dropLeadingWhitespace(line, maxSpaces: 3)
        guard let first = rest.first, first == "`" || first == "~" else { return nil }
        var count = 0
        var idx = rest.startIndex
        while idx < rest.endIndex && rest[idx] == first {
            count += 1
            idx = rest.index(after: idx)
        }
        guard count >= 3 else { return nil }
        let info = rest[idx...].trimmingCharacters(in: .whitespaces)
        // Backtick info strings cannot contain backticks per CommonMark.
        if first == "`" && info.contains("`") {
            return nil
        }
        let lang = info.split(whereSeparator: { $0.isWhitespace }).first.map(String.init)
        return (first, count, lang?.isEmpty == true ? nil : lang)
    }

    private static func isFenceClose(_ line: String, char: Character, minCount: Int) -> Bool {
        let rest = dropLeadingWhitespace(line, maxSpaces: 3)
        var count = 0
        var idx = rest.startIndex
        while idx < rest.endIndex && rest[idx] == char {
            count += 1
            idx = rest.index(after: idx)
        }
        guard count >= minCount else { return false }
        return rest[idx...].trimmingCharacters(in: .whitespaces).isEmpty
    }

    private static func isThematicBreak(_ line: String) -> Bool {
        let rest = dropLeadingWhitespace(line, maxSpaces: 3)
        let stripped = rest.filter { $0 != " " && $0 != "\t" }
        guard stripped.count >= 3, let first = stripped.first else { return false }
        guard first == "-" || first == "*" || first == "_" else { return false }
        return stripped.allSatisfy { $0 == first }
    }

    private static func parseHeading(_ line: String) -> (level: Int, text: String)? {
        let rest = dropLeadingWhitespace(line, maxSpaces: 3)
        var level = 0
        var idx = rest.startIndex
        while idx < rest.endIndex && rest[idx] == "#" && level < 7 {
            level += 1
            idx = rest.index(after: idx)
        }
        guard (1...6).contains(level) else { return nil }
        guard idx < rest.endIndex, rest[idx] == " " || rest[idx] == "\t" else { return nil }
        var title = rest[idx...].trimmingCharacters(in: .whitespaces)
        // Strip optional CommonMark closing ATX hashes only when preceded by whitespace.
        var trimmedEnd = title
        while trimmedEnd.last == "#" {
            trimmedEnd.removeLast()
        }
        if trimmedEnd.count < title.count {
            if trimmedEnd.isEmpty || trimmedEnd.last == " " || trimmedEnd.last == "\t" {
                title = trimmedEnd.trimmingCharacters(in: .whitespaces)
            }
        }
        return title.isEmpty ? nil : (level, title)
    }

    private static func parseBlockquoteLine(_ line: String) -> String? {
        let rest = dropLeadingWhitespace(line, maxSpaces: 3)
        guard rest.first == ">" else { return nil }
        var after = rest.dropFirst()
        if after.first == " " {
            after = after.dropFirst()
        }
        return String(after)
    }

    private static func parseListItem(_ line: String) -> (indentLevel: Int, marker: MarkdownListItem.Marker, text: String)? {
        let spaces = leadingSpaceCount(line)
        let indentLevel = min(spaces / 2, 4)
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return nil }

        // Unordered list markers (-, *, +, •) and GFM task items (- [ ] / - [x]).
        if let first = trimmed.first,
           first == "-" || first == "*" || first == "+" || first == "•",
           trimmed.count >= 2 {
            let afterMarker = trimmed.dropFirst()
            if afterMarker.first == " " || afterMarker.first == "\t" {
                let body = afterMarker.trimmingCharacters(in: .whitespaces)
                if body.hasPrefix("[ ] ") {
                    return (indentLevel, .task(checked: false), String(body.dropFirst(4)))
                }
                if body.hasPrefix("[x] ") || body.hasPrefix("[X] ") {
                    return (indentLevel, .task(checked: true), String(body.dropFirst(4)))
                }
                return (indentLevel, .bullet, body)
            }
        }

        // Ordered list markers (`1. `, `12) `).
        var digitEnd = trimmed.startIndex
        var digitCount = 0
        while digitEnd < trimmed.endIndex && trimmed[digitEnd].isASCII && trimmed[digitEnd].isNumber && digitCount < 9 {
            digitCount += 1
            digitEnd = trimmed.index(after: digitEnd)
        }
        if digitCount > 0, digitEnd < trimmed.endIndex {
            let sep = trimmed[digitEnd]
            if sep == "." || sep == ")" {
                let afterSep = trimmed.index(after: digitEnd)
                if afterSep < trimmed.endIndex && (trimmed[afterSep] == " " || trimmed[afterSep] == "\t") {
                    let ordinal = String(trimmed[..<afterSep])
                    let body = trimmed[afterSep...].trimmingCharacters(in: .whitespaces)
                    return (indentLevel, .ordered(ordinal), body)
                }
            }
        }

        return nil
    }

    private static func parsePipeRow(_ line: String) -> [String]? {
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        guard trimmed.contains("|") else { return nil }
        var body = Substring(trimmed)
        if body.hasPrefix("|") { body = body.dropFirst() }
        if body.hasSuffix("|") { body = body.dropLast() }
        var cells: [String] = []
        var current = ""
        var escaped = false
        for ch in body {
            if escaped {
                current.append(ch)
                escaped = false
            } else if ch == "\\" {
                escaped = true
            } else if ch == "|" {
                cells.append(current.trimmingCharacters(in: .whitespaces))
                current = ""
            } else {
                current.append(ch)
            }
        }
        cells.append(current.trimmingCharacters(in: .whitespaces))
        return cells.count >= 2 ? cells : nil
    }

    private static func isTableSeparatorRow(_ line: String, expectedColumns: Int) -> Bool {
        guard let cells = parsePipeRow(line), cells.count == expectedColumns else { return false }
        return cells.allSatisfy { cell in
            var s = Substring(cell.trimmingCharacters(in: .whitespaces))
            if s.first == ":" { s = s.dropFirst() }
            if s.last == ":" { s = s.dropLast() }
            return !s.isEmpty && s.allSatisfy { $0 == "-" }
        }
    }
}

// MARK: - Inline Markdown Styling

enum MarkdownInlineStyler {
    static func attributedString(
        from raw: String,
        accentColor: Color,
        colorScheme: ColorScheme
    ) -> AttributedString {
        guard var attributed = try? AttributedString(
            markdown: raw,
            options: AttributedString.MarkdownParsingOptions(
                allowsExtendedAttributes: true,
                interpretedSyntax: .inlineOnlyPreservingWhitespace,
                failurePolicy: .returnPartiallyParsedIfPossible
            )
        ) else {
            return AttributedString(raw)
        }

        let codeBg = colorScheme == .dark
            ? Color.white.opacity(0.10)
            : Color.black.opacity(0.07)
        let codeFg = colorScheme == .dark
            ? Color(red: 1.0, green: 0.78, blue: 0.56)
            : Color(red: 0.72, green: 0.28, blue: 0.06)

        for run in attributed.runs {
            let range = run.range
            if let intent = run.inlinePresentationIntent, intent.contains(.code) {
                attributed[range].font = .system(.callout, design: .monospaced)
                attributed[range].backgroundColor = codeBg
                attributed[range].foregroundColor = codeFg
            }
            if run.link != nil {
                attributed[range].foregroundColor = accentColor
                attributed[range].underlineStyle = .single
            }
        }
        return attributed
    }
}

// MARK: - Reusable Native SwiftUI Markdown View

/// Native SwiftUI block + inline Markdown renderer shared across main Chat, Aside Advisor,
/// Direct Discuss, and the Guidelines viewer (`SKILL.md`, System Prompts, Contexts).
struct MarkdownContentView: View {
    let content: String
    var baseFont: Font = .body
    var textColor: Color = .primary
    var accentColor: Color = .orange
    var compactSpacing: Bool = false

    @Environment(\.colorScheme) private var colorScheme

    private var blocks: [MarkdownBlock] {
        MarkdownBlockParser.parse(content)
    }

    private var blockSpacing: CGFloat {
        compactSpacing ? 7 : 10
    }

    var body: some View {
        VStack(alignment: .leading, spacing: blockSpacing) {
            if blocks.isEmpty {
                Text(content)
                    .font(baseFont)
                    .foregroundStyle(textColor)
                    .textSelection(.enabled)
            } else {
                ForEach(blocks) { block in
                    blockView(for: block)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func blockView(for block: MarkdownBlock) -> some View {
        switch block.kind {
        case .heading(let level, let text):
            inlineText(text)
                .font(headingFont(for: level))
                .foregroundStyle(level <= 2 ? textColor : textColor.opacity(0.92))
                .padding(.top, level <= 2 ? (compactSpacing ? 3 : 5) : 2)
                .textSelection(.enabled)
                .accessibilityAddTraits(.isHeader)

        case .paragraph(let text):
            inlineText(text)
                .font(baseFont)
                .foregroundStyle(textColor)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)

        case .codeBlock(let language, let code, let isClosed):
            MarkdownCodeBlockView(
                language: language,
                code: code,
                isClosed: isClosed,
                accentColor: accentColor
            )

        case .list(let items):
            VStack(alignment: .leading, spacing: compactSpacing ? 4 : 5) {
                ForEach(items) { item in
                    HStack(alignment: .firstTextBaseline, spacing: 7) {
                        listMarkerView(for: item.marker)
                        inlineText(item.text)
                            .font(baseFont)
                            .foregroundStyle(textColor)
                            .fixedSize(horizontal: false, vertical: true)
                            .textSelection(.enabled)
                    }
                    .padding(.leading, CGFloat(item.indentLevel) * 14)
                }
            }

        case .blockquote(let text):
            HStack(alignment: .top, spacing: 10) {
                RoundedRectangle(cornerRadius: 2)
                    .fill(accentColor.opacity(0.75))
                    .frame(width: 3)
                inlineText(text)
                    .font(baseFont)
                    .foregroundStyle(textColor.opacity(0.86))
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                (colorScheme == .dark ? Color.white.opacity(0.04) : Color.black.opacity(0.04)),
                in: RoundedRectangle(cornerRadius: 9)
            )

        case .table(let table):
            MarkdownTableView(
                table: table,
                accentColor: accentColor,
                colorScheme: colorScheme
            )

        case .thematicBreak:
            Rectangle()
                .fill(Color.primary.opacity(0.14))
                .frame(height: 1)
                .padding(.vertical, 4)
        }
    }

    private func inlineText(_ text: String) -> Text {
        Text(
            MarkdownInlineStyler.attributedString(
                from: text,
                accentColor: accentColor,
                colorScheme: colorScheme
            )
        )
    }

    @ViewBuilder
    private func listMarkerView(for marker: MarkdownListItem.Marker) -> some View {
        switch marker {
        case .bullet:
            Text(verbatim: "•")
                .font(baseFont.weight(.bold))
                .foregroundStyle(accentColor)
                .frame(minWidth: 10, alignment: .leading)
        case .ordered(let ordinal):
            Text(ordinal)
                .font(.footnote.monospacedDigit().weight(.semibold))
                .foregroundStyle(accentColor)
                .frame(minWidth: 18, alignment: .trailing)
        case .task(let checked):
            Image(systemName: checked ? "checkmark.square.fill" : "square")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(checked ? .green : .secondary)
                .accessibilityLabel(checked ? "Completed" : "Incomplete")
        }
    }

    private func headingFont(for level: Int) -> Font {
        switch level {
        case 1: return compactSpacing ? .headline.weight(.bold) : .title3.weight(.bold)
        case 2: return compactSpacing ? .subheadline.weight(.bold) : .headline.weight(.bold)
        case 3: return .subheadline.weight(.bold)
        default: return .footnote.weight(.bold)
        }
    }
}

// MARK: - Code Block Subview

private struct MarkdownCodeBlockView: View {
    let language: String?
    let code: String
    let isClosed: Bool
    let accentColor: Color

    @Environment(\.colorScheme) private var colorScheme
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text(language?.isEmpty == false ? (language ?? "code") : "code")
                    .font(.caption2.monospaced().weight(.semibold))
                    .foregroundStyle(.secondary)
                    .textCase(.lowercase)

                if !isClosed {
                    Text("streaming…")
                        .font(.caption2.monospaced())
                        .foregroundStyle(accentColor.opacity(0.85))
                }

                Spacer(minLength: 8)

                Button {
                    UIPasteboard.general.string = code
                    copied = true
                    Task { @MainActor in
                        try? await Task.sleep(for: .seconds(1.6))
                        copied = false
                    }
                } label: {
                    Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(copied ? .green : .secondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(
                            Color.primary.opacity(0.06),
                            in: Capsule()
                        )
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Copy code block")
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(colorScheme == .dark ? Color.white.opacity(0.05) : Color.black.opacity(0.05))

            Divider()
                .overlay(Color.primary.opacity(0.08))

            ScrollView(.horizontal) {
                Text(code)
                    .font(.system(.footnote, design: .monospaced))
                    .foregroundStyle(colorScheme == .dark ? Color(red: 0.90, green: 0.93, blue: 0.98) : .primary)
                    .textSelection(.enabled)
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollIndicators(.automatic)
        }
        .background(
            colorScheme == .dark ? Color(red: 0.04, green: 0.05, blue: 0.085) : Color(UIColor.secondarySystemBackground),
            in: RoundedRectangle(cornerRadius: 11)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 11)
                .stroke(Color.primary.opacity(0.11), lineWidth: 1)
        )
    }
}

// MARK: - Pipe Table Subview

private struct MarkdownTableView: View {
    let table: MarkdownTableData
    let accentColor: Color
    let colorScheme: ColorScheme

    var body: some View {
        ScrollView(.horizontal) {
            Grid(alignment: .leading, horizontalSpacing: 0, verticalSpacing: 0) {
                GridRow {
                    ForEach(table.headers) { header in
                        Text(
                            MarkdownInlineStyler.attributedString(
                                from: header.text,
                                accentColor: accentColor,
                                colorScheme: colorScheme
                            )
                        )
                        .font(.caption.weight(.bold))
                        .foregroundStyle(.primary)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.06))
                    }
                }

                ForEach(table.rows) { row in
                    GridRow {
                        ForEach(row.cells) { cell in
                            Text(
                                MarkdownInlineStyler.attributedString(
                                    from: cell.text,
                                    accentColor: accentColor,
                                    colorScheme: colorScheme
                                )
                            )
                            .font(.caption)
                            .foregroundStyle(.primary)
                            .textSelection(.enabled)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(
                                row.rowIndex.isMultiple(of: 2)
                                    ? Color.clear
                                    : (colorScheme == .dark ? Color.white.opacity(0.03) : Color.black.opacity(0.03))
                            )
                        }
                    }
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 10))
            .overlay(
                RoundedRectangle(cornerRadius: 10)
                    .stroke(Color.primary.opacity(0.12), lineWidth: 1)
            )
        }
        .scrollIndicators(.automatic)
    }
}

#Preview {
    ScrollView {
        MarkdownContentView(
            content: """
            # Release Summary
            Here is a quick status with **bold**, *italic*, ~~old~~, `inline_code()`, and a [Link](https://example.com).

            > All 55 backend tests passed on Follower -> Leader forwarding.

            - Top-level bullet
              - Nested bullet with `code`
            - [x] Verified `GetSkillContent`
            - [ ] Archive TestFlight build on macOS

            1. Rebuild XCFramework
            2. Run `xcodegen generate`

            ```swift
            struct Greeting: Sendable {
                let text = "Hello Anvil"
            }
            ```

            | Check | Status |
            | --- | --- |
            | Follower RPC | Pass |
            | Auth Scope | Read-Only |

            ---
            Done!
            """
        )
        .padding()
    }
    .preferredColorScheme(.dark)
}
