// The block editor has no front matter: it would turn it into a rule and a
// heading. It is kept aside, unchanged, while the rest of a page is edited.

// The first line must be a `key:`, so that a page starting with a horizontal
// rule is not mistaken for front matter.
const FRONT_MATTER = /^---[ \t]*\r?\n(?=[\w"'][^\r\n]*?:(?:[ \t]|\r?\n))[^]*?\r?\n---[ \t]*(?:\r?\n(?:[ \t]*\r?\n)*|$)/;

export function splitFrontMatter(markdown: string): { frontMatter: string; body: string } {
  const frontMatter = FRONT_MATTER.exec(markdown)?.[0] ?? "";
  return { frontMatter, body: markdown.slice(frontMatter.length) };
}

export function joinFrontMatter(frontMatter: string, body: string): string {
  const separator = frontMatter && body && !frontMatter.endsWith("\n") ? "\n\n" : "";
  return frontMatter + separator + body;
}
