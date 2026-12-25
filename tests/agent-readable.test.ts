import { describe, expect, it } from "vitest";
import { readable } from "@/server/agent/readable";

describe("tool answers on the page", () => {
  it("writes JSON as lines, without empty values", () => {
    const service = { service: { name: "db", icon: null, runtime: { port: 5432, ports: [] }, tags: ["a", "b"], off: false, n: 0 } };
    expect(readable(JSON.stringify(service))).toBe("name: db\nruntime:\n  port: 5432\ntags:\n  - a\n  - b\noff: false\nn: 0");
    expect(readable(JSON.stringify(service), true)).toBeNull();
    expect(readable('{"projects":[{"id":"1","name":"A"},{"id":"2","at":{"x":1}}]}')).toBe("- id: 1\n  name: A\n- id: 2\n  at:\n    x: 1");
    expect(readable('{"projects":[]}')).toBe("(nothing)");
  });

  it("shows logs, command output and errors as text", () => {
    expect(readable('{"status":"success","logs":"one\\ntwo\\n","offset":8}')).toBe("one\ntwo");
    expect(readable('{"output":"no such file","exitCode":2}', true)).toBe("no such file\n(exit code 2)");
    expect(readable('HTTP 400: {"error":"Name is taken."}')).toBe("Name is taken.");
    expect(readable("plain text")).toBe("plain text");
    expect(readable('{"cut": "her\n… (12 characters left out')).toContain('{"cut"');
  });
});
