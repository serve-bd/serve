/** Statuses a bulk stop or start leaves alone: already there, or on the way. */
const SKIP: Record<"stop" | "start", string[]> = {
  stop: ["stopped", "idle"],
  start: ["running", "building", "deploying", "restarting"],
};

/**
 * The services of an environment a bulk stop or start acts on, as groups run one after the other:
 * databases start first and stop last, so apps never run without them.
 */
export function controlGroups(services: { id: string; type: string; status: string }[], command: "stop" | "start") {
  const targets = services.filter((s) => !SKIP[command].includes(s.status));
  const databases = targets.filter((s) => s.type === "database").map((s) => s.id);
  const rest = targets.filter((s) => s.type !== "database").map((s) => s.id);
  return (command === "start" ? [databases, rest] : [rest, databases]).filter((g) => g.length);
}
