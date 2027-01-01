export type DiffLine = { kind: "same" | "add" | "remove"; text: string } | { kind: "skip"; count: number };
