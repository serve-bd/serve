import type { AiChoice, AiMode } from "@/lib/ai";

export type Command = "new" | "compact" | "model" | "deploy" | "logs" | "status";
type Service = { id: string; name: string; projectName: string };

/** What picking an entry does. `fill` puts text in the box: the next list follows. */
export type Entry = { key: string; label: string; hint?: string; does: Action };
export type Action =
  | { type: "fill"; text: string }
  | { type: "new" | "compact" }
  | { type: "model"; providerId: string; model: string }
  | { type: "send"; text: string; service?: string };

const COMMANDS: { name: Command; hint: string; list?: "service" | "model" }[] = [
  { name: "new", hint: "Start a new chat" },
  { name: "deploy", hint: "Deploy a service", list: "service" },
  { name: "logs", hint: "Read a service's logs and explain problems", list: "service" },
  { name: "status", hint: "Check all services" },
  { name: "model", hint: "Change the model", list: "model" },
  { name: "compact", hint: "Summarize this chat, so it costs less to go on" },
];

export type Situation = {
  /** In a chat, not at the start of a new one. */
  inChat: boolean;
  working: boolean;
  mode: AiMode;
  can: { deploy: boolean; logs: boolean };
  choices: AiChoice[];
  /** Undefined while they load. */
  services?: Service[];
};

/** Commands that make sense now: nothing is offered that would be refused. */
function offered(name: Command, s: Situation) {
  if (name === "new") return s.inChat;
  if (name === "model") return true;
  if (s.working) return false;
  if (name === "compact") return s.inChat;
  if (name === "deploy") return s.can.deploy && s.mode === "ask";
  if (name === "logs") return s.can.logs;
  return true;
}

/** Which list a text in the box opens. Null: it is a normal message, like a path. */
export function commandIn(text: string): { name: string; rest: string | null } | null {
  const m = /^\/([a-z]*)(?:[ ]+([^\n]*))?$/i.exec(text);
  return m && { name: m[1].toLowerCase(), rest: text.includes(" ") ? (m[2] ?? "") : null };
}

/** The entries for the text in the box. Null: no list. "loading": the services are on their way. */
export function entriesFor(text: string, s: Situation): Entry[] | "loading" | null {
  const typed = commandIn(text);
  if (!typed) return null;
  const { name, rest } = typed;
  const commands = COMMANDS.filter((c) => offered(c.name, s));
  if (rest === null) {
    const hits = commands.filter((c) => c.name.startsWith(name));
    return hits.length ? hits.map((c) => ({ key: c.name, label: `/${c.name}`, hint: c.hint, does: c.list ? { type: "fill", text: `/${c.name} ` } : run(c.name) })) : null;
  }
  const command = commands.find((c) => c.name === name);
  if (!command?.list) return null;
  const words = rest.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (e: Entry) => words.every((w) => `${e.label} ${e.hint}`.toLowerCase().includes(w));
  if (command.list === "model")
    return s.choices
      .flatMap((c) =>
        c.models.map((m): Entry => ({ key: `${c.providerId} ${m.id}`, label: m.label, hint: c.providerName, does: { type: "model", providerId: c.providerId, model: m.id } })),
      )
      .filter(matches);
  if (!s.services) return "loading";
  return s.services
    .map((x): Entry => {
      const target = `${x.name} in ${x.projectName}`;
      const ask = command.name === "deploy" ? `Deploy ${target}.` : `Read the latest logs of ${target}. Tell me what goes wrong, if anything.`;
      return { key: x.id, label: x.name, hint: x.projectName, does: { type: "send", text: ask, service: x.id } };
    })
    .filter(matches);
}

const run = (name: Command): Action =>
  name === "new" || name === "compact" ? { type: name } : { type: "send", text: "Check the status of all my services. Tell me which ones need attention, and why." };
