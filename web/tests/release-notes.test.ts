import { describe, expect, it } from "vitest";
import { noteBlocks, noteSpans } from "@/lib/release-notes";

describe("release notes", () => {
  it("reads headings, lists and paragraphs", () => {
    const md = "### Changed\n- One\n- Two\n\nCompare: [a](https://x)\nmore\n\nNext";
    expect(noteBlocks(md)).toEqual([
      { kind: "heading", text: "Changed" },
      { kind: "list", items: ["One", "Two"] },
      { kind: "paragraph", text: "Compare: [a](https://x) more" },
      { kind: "paragraph", text: "Next" },
    ]);
  });

  it("keeps only http links", () => {
    expect(noteSpans("see [x](https://a.b) and [y](javascript:alert(1)) `c` **d**")).toEqual([
      { kind: "text", text: "see " },
      { kind: "link", text: "x", href: "https://a.b" },
      { kind: "text", text: " and " },
      { kind: "text", text: "y" },
      { kind: "text", text: ") " },
      { kind: "code", text: "c" },
      { kind: "text", text: " " },
      { kind: "bold", text: "d" },
    ]);
  });
});
