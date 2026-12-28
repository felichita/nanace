import { describe, expect, it } from "vitest";

import { joinFrontMatter, splitFrontMatter } from "./frontMatter";

describe("front matter", () => {
  it("is split from the body and joined back unchanged", () => {
    for (const [frontMatter, body] of [
      ["---\ntitle: x\n---\n\n", "# Body"],
      ["---\r\ntitle: x\r\nlist:\r\n  - a\r\n---\r\n", "Body\r\n"],
      ["---\ntags:\n  - a\n---\n", "Body\n\n---\n\nafter a rule"],
      ["---\ntitle: x\n---", ""],
      ["---\ntitle: x\n---\n\n", "    indented code"],
      ["", "Body"],
    ]) {
      const markdown = frontMatter + body;
      expect(splitFrontMatter(markdown)).toEqual({ frontMatter, body });
      expect(joinFrontMatter(frontMatter, body)).toBe(markdown);
    }
  });

  it("does not mistake horizontal rules for front matter", () => {
    for (const markdown of ["---\n\nText: here\n\n---\n", "---\nplain text\n---\n", "---\ntitle: x\n", "a\n---\nb: c\n---\n"]) {
      expect(splitFrontMatter(markdown)).toEqual({ frontMatter: "", body: markdown });
    }
  });

  it("stays separate from text added to a page that had none", () => {
    expect(joinFrontMatter("---\ntitle: x\n---", "Body\n")).toBe("---\ntitle: x\n---\n\nBody\n");
  });
});
