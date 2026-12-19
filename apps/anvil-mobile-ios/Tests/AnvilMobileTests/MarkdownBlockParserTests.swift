import XCTest
@testable import AnvilAgents

final class MarkdownBlockParserTests: XCTestCase {
    func testHeadingsAndCommonMarkClosingHashes() {
        let md = """
        # Primary Heading
        ### C#
        ## Section Title ##
        ###### Deep Heading ###   
        """

        let blocks = MarkdownBlockParser.parse(md)
        XCTAssertEqual(blocks.count, 4)
        XCTAssertEqual(blocks[0].kind, .heading(level: 1, text: "Primary Heading"))
        XCTAssertEqual(blocks[1].kind, .heading(level: 3, text: "C#"))
        XCTAssertEqual(blocks[2].kind, .heading(level: 2, text: "Section Title"))
        XCTAssertEqual(blocks[3].kind, .heading(level: 6, text: "Deep Heading"))
    }

    func testClosedAndStreamingUnclosedCodeBlocks() {
        let closed = """
        ```swift
        let x = 1
        print(x)
        ```
        """
        let closedBlocks = MarkdownBlockParser.parse(closed)
        XCTAssertEqual(closedBlocks.count, 1)
        XCTAssertEqual(
            closedBlocks[0].kind,
            .codeBlock(language: "swift", code: "let x = 1\nprint(x)", isClosed: true)
        )

        let streaming = """
        Intro line.

        ```rust
        fn main() {
            println!("streaming");
        """
        let streamingBlocks = MarkdownBlockParser.parse(streaming)
        XCTAssertEqual(streamingBlocks.count, 2)
        XCTAssertEqual(streamingBlocks[0].kind, .paragraph(text: "Intro line."))
        XCTAssertEqual(
            streamingBlocks[1].kind,
            .codeBlock(
                language: "rust",
                code: "fn main() {\n    println!(\"streaming\");",
                isClosed: false
            )
        )
    }

    func testTildeCodeFenceAllowsBackticksInside() {
        let md = """
        ~~~markdown
        ```bash
        echo hi
        ```
        ~~~
        """
        let blocks = MarkdownBlockParser.parse(md)
        XCTAssertEqual(blocks.count, 1)
        XCTAssertEqual(
            blocks[0].kind,
            .codeBlock(language: "markdown", code: "```bash\necho hi\n```", isClosed: true)
        )
    }

    func testNestedUnorderedOrderedAndTaskListsWithContinuations() {
        let md = """
        - Top item
          continued line
          - Nested bullet
        1. First step
        2. Second step
        - [x] Done task
        - [ ] Pending task
        """
        let blocks = MarkdownBlockParser.parse(md)
        XCTAssertEqual(blocks.count, 1)
        guard case .list(let items) = blocks[0].kind else {
            return XCTFail("Expected a list block")
        }
        XCTAssertEqual(items.count, 6)
        XCTAssertEqual(items[0].indentLevel, 0)
        XCTAssertEqual(items[0].marker, .bullet)
        XCTAssertEqual(items[0].text, "Top item\ncontinued line")
        XCTAssertEqual(items[1].indentLevel, 1)
        XCTAssertEqual(items[1].marker, .bullet)
        XCTAssertEqual(items[1].text, "Nested bullet")
        XCTAssertEqual(items[2].marker, .ordered("1."))
        XCTAssertEqual(items[3].marker, .ordered("2."))
        XCTAssertEqual(items[4].marker, .task(checked: true))
        XCTAssertEqual(items[4].text, "Done task")
        XCTAssertEqual(items[5].marker, .task(checked: false))
        XCTAssertEqual(items[5].text, "Pending task")
    }

    func testBlockquotesHorizontalRulesAndPipeTables() {
        let md = """
        > Guardrail notice
        > Stay on master.

        ---

        | Role | Scope | Status |
        | --- | :---: | ---: |
        | Builder | `View` | Ready |
        | Admin | `Admin` | Gated |
        """
        let blocks = MarkdownBlockParser.parse(md)
        XCTAssertEqual(blocks.count, 3)
        XCTAssertEqual(blocks[0].kind, .blockquote(text: "Guardrail notice\nStay on master."))
        XCTAssertEqual(blocks[1].kind, .thematicBreak)
        guard case .table(let table) = blocks[2].kind else {
            return XCTFail("Expected a table block")
        }
        XCTAssertEqual(table.headers.map(\.text), ["Role", "Scope", "Status"])
        XCTAssertEqual(table.rows.count, 2)
        XCTAssertEqual(table.rows[0].rowIndex, 0)
        XCTAssertEqual(table.rows[0].cells.map(\.text), ["Builder", "`View`", "Ready"])
        XCTAssertEqual(table.rows[1].rowIndex, 1)
        XCTAssertEqual(table.rows[1].cells.map(\.text), ["Admin", "`Admin`", "Gated"])
    }
}
