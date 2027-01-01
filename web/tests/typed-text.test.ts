import { expect, it } from "vitest";
import { composeVariables, guessVarKind } from "@/lib/compose-vars";
import { joinArgs, splitArgs } from "@/lib/deploy-options";
import { duration } from "@/lib/duration";
import { parseEnvFile } from "@/lib/env-file";

it("reads a .env file like docker compose", () => {
  const text = '# note\nexport A=1 # one\nB=\'as $is\\n\'\nC="two\\nlines"\nD="over\nlines"\n\nE=';
  expect(parseEnvFile(text)).toEqual({ values: { A: "1", B: "as $is\\n", C: "two\nlines", D: "over\nlines", E: "" } });
  expect(parseEnvFile("A=1\nnonsense")).toEqual({ error: "line 2: use KEY=value" });
  expect(parseEnvFile('A="open')).toEqual({ error: "line 1: the quote is not closed" });
});

it("finds the variables of a compose file", () => {
  const found = composeVariables("a: ${DB_PASSWORD}\nb: ${PORT:-80} # ${NOT_THIS}\nc: $${ESCAPED}\nd: ${KEY:?Set a key}\n");
  expect(found.map((v) => [v.name, v.hasDefault, v.required, v.message])).toEqual([
    ["DB_PASSWORD", false, false, null],
    ["PORT", true, false, null],
    ["KEY", false, true, "Set a key"],
  ]);
  // A key of another company is never made up.
  expect(["DB_PASSWORD", "SESSION_SECRET", "APP_URL", "STRIPE_SECRET_KEY", "SMTP_PASSWORD", "NAME"].map(guessVarKind)).toEqual([
    "password",
    "secret",
    "publicUrl",
    "value",
    "value",
    "value",
  ]);
});

it("splits a command line like a shell, and joins it back", () => {
  const args = ["sh", "-c", "echo 'hi' \"$HOME\"", "", "a b"];
  expect(splitArgs(joinArgs(args))).toEqual(args);
  expect(splitArgs(`a\\ b "c 'd'" e''`)).toEqual(["a b", "c 'd'", "e"]);
  expect(() => splitArgs("echo 'open")).toThrow("A quote is not closed.");
});

it("says how long something lasted", () => {
  const after = (minutes: number) => duration("2027-01-01T00:00:00Z", new Date(Date.UTC(2027, 0, 1, 0, minutes)).toISOString());
  expect([0, 12, 210, 2879, 5760].map(after)).toEqual(["1 min", "12 min", "3.5 h", "2 days", "4 days"]);
});
