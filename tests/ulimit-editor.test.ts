import { describe, expect, it } from "vitest";
import { ulimitRows, ulimitValues } from "@/app/(app)/projects/[projectId]/services/[serviceId]/settings/ulimit-editor";
import { ulimitProblem } from "@/server/deploy/options";

describe("ulimit rows", () => {
  it("keeps saved limits the same", () => {
    const limits = [
      { name: "nofile", soft: 1024, hard: 4096 },
      { name: "memlock", soft: -1, hard: -1 },
      { name: "core", soft: 0, hard: 0 },
    ];
    expect(ulimitValues(ulimitRows(limits))).toEqual(limits);
  });

  it("uses the soft limit when the hard one is empty, and never turns an empty limit into 0", () => {
    expect(ulimitValues([{ name: "nofile", soft: "65536", hard: "" }])).toEqual([{ name: "nofile", soft: 65536, hard: 65536 }]);
    expect(ulimitProblem(ulimitValues([{ name: "nofile", soft: "", hard: "" }])[0])).toMatch(/whole number/);
  });
});
