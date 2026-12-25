/** What a tool call looks like in its answer when it only carries text: a command's output, a log. */
const TEXT_KEYS = ["output", "logs", "logTail"];

const empty = (v: unknown): boolean => v === null || v === undefined || v === "" || (typeof v === "object" && Object.values(v as object).every(empty));

/** Lines a person can read, like YAML, without the empty values. */
function lines(value: unknown, indent = ""): string[] {
  if (Array.isArray(value))
    return value
      .filter((v) => !empty(v))
      .flatMap((v) => (typeof v === "object" ? lines(v, `${indent}  `).map((l, i) => (i ? l : `${indent}- ${l.slice(indent.length + 2)}`)) : [`${indent}- ${v}`]));
  return Object.entries(value as object)
    .filter(([, v]) => !empty(v))
    .flatMap(([k, v]) => {
      if (typeof v === "object") return [`${indent}${k}:`, ...lines(v, `${indent}  `)];
      const text = String(v);
      return text.includes("\n")
        ? [
            `${indent}${k}:`,
            ...text
              .trimEnd()
              .split("\n")
              .map((l) => `${indent}  ${l}`),
          ]
        : [`${indent}${k}: ${text}`];
    });
}

/**
 * An answer of the API for the page: the AI gets the JSON, a person gets text. `change`: a
 * finished change answers with the whole new thing, which its card already says better: only a
 * command's output is kept.
 */
export function readable(answer: string, change = false): string | null {
  const [, status, body] = /^(?:HTTP (\d+): )?([\s\S]*)$/.exec(answer)!;
  let data: unknown;
  try {
    data = JSON.parse(body);
  } catch {
    // Plain text, or JSON that was cut.
    return answer;
  }
  if (!data || typeof data !== "object") return answer;
  const o = data as Record<string, unknown>;
  if (status) return typeof o.error === "string" ? o.error : answer;
  const key = TEXT_KEYS.find((k) => typeof o[k] === "string");
  if (key) {
    const code = typeof o.exitCode === "number" && o.exitCode !== 0 ? `\n(exit code ${o.exitCode})` : "";
    return `${String(o[key]).trimEnd() || "(no output)"}${code}`;
  }
  if (change) return null;
  const values = Object.values(o);
  const inner = !Array.isArray(data) && values.length === 1 && values[0] && typeof values[0] === "object" ? values[0] : data;
  return lines(inner).join("\n") || "(nothing)";
}
