export { parseEnvFile } from "@/lib/env-file";

export type StackKind = "git" | "image" | "upload" | "database" | "compose";

/* ------------------------------------------------------------------ dependencies */

export type Dependency = { on: string; condition: "healthy" | "started" };
