/**
 * The small part of Markdown that release notes use: headings, bullet lists, paragraphs, and
 * inline links, code and bold. Anything else shows as plain text.
 */
export type NoteBlock = { kind: "heading"; text: string } | { kind: "list"; items: string[] } | { kind: "paragraph"; text: string };

export type NoteSpan = { kind: "text"; text: string } | { kind: "code"; text: string } | { kind: "bold"; text: string } | { kind: "link"; text: string; href: string };

export function noteBlocks(markdown: string): NoteBlock[] {
  const blocks: NoteBlock[] = [];
  // A blank line ends a paragraph; lines right after each other join into one.
  let blank = true;
  for (const raw of markdown.replace(/\r\n?/g, "\n").split("\n")) {
    const line = raw.trim();
    const last = blocks.at(-1);
    const heading = /^#{1,6}\s+(.*)$/.exec(line);
    const item = /^[-*+]\s+(.*)$/.exec(line);
    if (!line) {
      blank = true;
      continue;
    }
    if (heading) blocks.push({ kind: "heading", text: heading[1] });
    else if (item) {
      if (last?.kind === "list") last.items.push(item[1]);
      else blocks.push({ kind: "list", items: [item[1]] });
    } else if (last?.kind === "paragraph" && !blank) last.text += ` ${line}`;
    else blocks.push({ kind: "paragraph", text: line });
    blank = false;
  }
  return blocks;
}

/** Links keep only http and https addresses; any other link shows as its text. */
export function noteSpans(text: string): NoteSpan[] {
  const spans: NoteSpan[] = [];
  const pattern = /\[([^\]]+)\]\(([^)\s]+)\)|`([^`]+)`|\*\*([^*]+)\*\*/g;
  let at = 0;
  for (const m of text.matchAll(pattern)) {
    if (m.index > at) spans.push({ kind: "text", text: text.slice(at, m.index) });
    if (m[1] !== undefined) spans.push(/^https?:\/\//i.test(m[2]) ? { kind: "link", text: m[1], href: m[2] } : { kind: "text", text: m[1] });
    else if (m[3] !== undefined) spans.push({ kind: "code", text: m[3] });
    else spans.push({ kind: "bold", text: m[4] });
    at = m.index + m[0].length;
  }
  if (at < text.length) spans.push({ kind: "text", text: text.slice(at) });
  return spans;
}
