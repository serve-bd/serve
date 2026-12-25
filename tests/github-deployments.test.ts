import { describe, expect, it, vi } from "vitest";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));

const { createRequest, environmentName, githubState, stateRequest } = await import("@/server/git/github-deployments");

const web = { name: "web", preview: false, environment: "production" };

describe("GitHub deployments", () => {
  it("gives each service, environment and its previews their own name", () => {
    expect(environmentName(web)).toBe("web / production");
    expect(environmentName({ ...web, environment: "staging" })).toBe("web / staging");
    expect(environmentName({ ...web, environment: null })).toBe("web / production");
    expect(environmentName({ ...web, preview: true })).toBe("web / preview");
  });
  it("deploys exactly the commit, whatever other checks say", () => {
    const r = createRequest("https://api.github.com", "acme/web", "abc", web, "Serve");
    expect(r.url).toBe("https://api.github.com/repos/acme/web/deployments");
    expect(r.body).toMatchObject({ ref: "abc", auto_merge: false, required_contexts: [], production_environment: true, transient_environment: false });
    expect(createRequest("a", "b", "c", { ...web, preview: true }, "Serve").body).toMatchObject({ production_environment: false, transient_environment: true });
    expect(createRequest("a", "b", "c", { ...web, environment: "staging" }, "Serve").body).toMatchObject({ production_environment: false, transient_environment: false });
  });
  it("links the app only once it is live", () => {
    const info = { appUrl: "https://web.example.com", logUrl: null };
    expect(stateRequest("a", "b", "7", "success", info).body).toEqual({ state: "success", auto_inactive: false, environment_url: "https://web.example.com" });
    expect(stateRequest("a", "b", "7", "failure", info).body).toEqual({ state: "failure", auto_inactive: false });
  });
  it("knows every state of a deployment", () => {
    expect((["waiting", "queued", "building", "deploying", "success", "failed", "cancelled", "superseded"] as const).map(githubState)).toEqual([
      "pending",
      "queued",
      "in_progress",
      "in_progress",
      "success",
      "failure",
      "inactive",
      "inactive",
    ]);
  });
});
