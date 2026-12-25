export type DiffLine = { kind: "same" | "add" | "remove"; text: string } | { kind: "skip"; count: number };

/** Longest middle part compared line by line (n × m steps); a larger one is shown as replaced. */
const MAX_STEPS = 4_000_000;

/** What changed between two texts, line by line, with `context` unchanged lines around each change. */
export function lineDiff(before: string, after: string, context = 3): DiffLine[] {
  const a = before.split("\n");
  const b = after.split("\n");
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let end = 0;
  while (end < a.length - start && end < b.length - start && a[a.length - 1 - end] === b[b.length - 1 - end]) end++;
  const [x, y] = [a.slice(start, a.length - end), b.slice(start, b.length - end)];
  const out: Exclude<DiffLine, { kind: "skip" }>[] = a.slice(0, start).map((text) => ({ kind: "same", text }));
  if (x.length * y.length > MAX_STEPS) {
    out.push(...x.map((text) => ({ kind: "remove" as const, text })), ...y.map((text) => ({ kind: "add" as const, text })));
  } else {
    // Length of the longest common part of x from i and y from j.
    const width = y.length + 1;
    const common = new Uint32Array((x.length + 1) * width);
    for (let i = x.length - 1; i >= 0; i--)
      for (let j = y.length - 1; j >= 0; j--)
        common[i * width + j] = x[i] === y[j] ? common[(i + 1) * width + j + 1] + 1 : Math.max(common[(i + 1) * width + j], common[i * width + j + 1]);
    let [i, j] = [0, 0];
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) {
        out.push({ kind: "same", text: x[i++] });
        j++;
      } else if (i < x.length && (j === y.length || common[(i + 1) * width + j] >= common[i * width + j + 1])) out.push({ kind: "remove", text: x[i++] });
      else out.push({ kind: "add", text: y[j++] });
    }
  }
  if (end) out.push(...a.slice(a.length - end).map((text) => ({ kind: "same" as const, text })));

  const near = new Set<number>();
  out.forEach((l, at) => {
    if (l.kind !== "same") for (let k = at - context; k <= at + context; k++) near.add(k);
  });
  const shown: DiffLine[] = [];
  out.forEach((l, at) => {
    const last = shown.at(-1);
    if (near.has(at)) shown.push(l);
    else if (last?.kind === "skip") last.count++;
    else shown.push({ kind: "skip", count: 1 });
  });
  return shown;
}
