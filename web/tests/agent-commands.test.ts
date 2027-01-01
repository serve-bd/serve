import { describe, expect, it } from "vitest";
import { entriesFor, type Situation } from "@/components/agent/commands";

const base: Situation = {
  inChat: true,
  working: false,
  mode: "ask",
  can: { deploy: true, logs: true },
  choices: [
    {
      providerId: "p",
      providerName: "Fake",
      models: [
        { id: "m1", label: "Big", images: true },
        { id: "m2", label: "Small", images: false },
      ],
    },
  ],
  services: [
    { id: "s1", name: "web", projectName: "Shop" },
    { id: "s2", name: "web", projectName: "Blog" },
  ],
};
const labels = (text: string, s: Partial<Situation> = {}) => {
  const e = entriesFor(text, { ...base, ...s });
  return Array.isArray(e) ? e.map((x) => x.label) : e;
};

describe("the agent's commands", () => {
  it("lists what makes sense now", () => {
    expect(labels("/")).toEqual(["/new", "/deploy", "/logs", "/status", "/model", "/compact"]);
    expect(labels("/", { inChat: false })).toEqual(["/deploy", "/logs", "/status", "/model"]);
    expect(labels("/", { working: true })).toEqual(["/new", "/model"]);
    expect(labels("/", { mode: "read" })).not.toContain("/deploy");
    expect(labels("/", { can: { deploy: false, logs: false } })).toEqual(["/new", "/status", "/model", "/compact"]);
    expect(labels("/DE")).toEqual(["/deploy"]);
  });

  it("leaves normal messages alone", () => {
    for (const text of ["", "hello /new", "/etc/hosts is missing", "/etc", "/new line please", "/deploy web\nand more"]) expect(labels(text)).toBeNull();
  });

  it("tells services with the same name apart", () => {
    expect(labels("/deploy ")).toEqual(["web", "web"]);
    const hit = entriesFor("/deploy web blog", base);
    expect(hit).toMatchObject([{ does: { type: "send", text: "Deploy web in Blog.", service: "s2" } }]);
    expect(labels("/logs nothing")).toEqual([]);
    expect(labels("/logs ", { services: undefined })).toBe("loading");
    expect(entriesFor("/model small", base)).toMatchObject([{ does: { type: "model", model: "m2" } }]);
  });
});
