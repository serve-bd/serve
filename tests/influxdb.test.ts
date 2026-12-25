import { describe, expect, it, vi } from "vitest";

vi.stubEnv("BETTER_AUTH_SECRET", "a-secret-for-tests-only-0123456789");

import { encrypt } from "@/server/crypto";
import { credsFromEnv, dumpCommands, engineOfImage } from "@/server/backups/compose";
import { hashedToken, influxPassword, influxRestore } from "@/server/databases/influx";
import { databaseConfigIssues, databasePlan, databaseUrl } from "@/server/databases/options";
import { hasDataTools, type DatabaseConfig } from "@/server/services/types";

const cfg = (extra: Partial<DatabaseConfig> = {}): DatabaseConfig => ({
  engine: "influxdb",
  version: "2.10-alpine",
  username: "admin",
  password: "",
  token: encrypt("tok-123"),
  database: "app",
  backupRetention: 7,
  ...extra,
});

describe("InfluxDB", () => {
  it("starts with a login, a token and the data on its volume", () => {
    const plan = databasePlan(cfg({ customConfig: "query-concurrency = 7" }), "a-password-1", "/d/s");
    expect(plan.env).toMatchObject({ DOCKER_INFLUXDB_INIT_ADMIN_TOKEN: "tok-123", DOCKER_INFLUXDB_INIT_BUCKET: "app", DOCKER_INFLUXDB_INIT_ORG: "main" });
    // A configuration file without the paths would move the data out of the volume.
    expect(plan.env.INFLUXD_BOLT_PATH).toBe("/var/lib/influxdb2/influxd.bolt");
    expect(databasePlan(cfg({ dataMountPath: "/data/" }), "p", "/d/s").env.INFLUXD_ENGINE_PATH).toBe("/data/engine");
    expect(plan.healthcheck.join(" ")).not.toContain("tok-123");
  });

  it("speaks TLS only once it is on", () => {
    const on = cfg({ tls: { enabled: true } });
    const plan = databasePlan(on, "p", "/d/s");
    expect(plan.cmd?.join(" ")).toContain("--tls-cert");
    expect(plan.healthcheck[1]).toContain("https://127.0.0.1:8086");
    expect(databaseUrl(on, plan.creds, "db", 8086)).toBe("https://db:8086");
    expect(databaseUrl(cfg(), plan.creds, "db", 8086)).toBe("http://db:8086");
  });

  it("restores the whole server only from a backup that holds its own token", () => {
    // As InfluxDB 2.10 writes it.
    expect(hashedToken("zz-token-1")).toBe("$influxdb2-sha256$xZTE-IRc2tVCGiWY0KA9WCHJhGduXLsVx7MaOVQYIqs=");
    const script = influxRestore({ username: "admin", password: "pw", database: "app", token: "zz-token-1" });
    expect(script.indexOf('"token":"zz-token-1"')).toBeLessThan(script.indexOf("--full"));
    expect(script).toContain("|| back");
  });

  it("keeps a new password off the command line", () => {
    const script = influxPassword({ username: "admin", password: "old", database: "app", token: "t" }, "new-password-1");
    expect(script).toMatch(/printf .*new-password-1.*\| curl .*-K -/);
  });

  it("finds version 2 in compose stacks, and asks for its token", () => {
    expect(engineOfImage("influxdb:2")).toBe("influxdb");
    expect(engineOfImage("docker.io/library/influxdb:2.7-alpine")).toBe("influxdb");
    for (const other of ["influxdb", "influxdb:latest", "influxdb:1.8", "influxdb:3-core", "influxdb:20"]) expect(engineOfImage(other)).toBeNull();
    expect(credsFromEnv("influxdb", {})).toContain("DOCKER_INFLUXDB_INIT_ADMIN_TOKEN");
    const creds = credsFromEnv("influxdb", { DOCKER_INFLUXDB_INIT_ADMIN_TOKEN: "t", DOCKER_INFLUXDB_INIT_ORG: "my org" });
    if (typeof creds === "string") throw new Error(creds);
    expect(dumpCommands("influxdb", creds).restore).toContain("--new-org 'my org'");
  });

  it("refuses scripts it would skip, and has no data page", () => {
    expect(databaseConfigIssues(cfg({ initScripts: [{ name: "a.sql", content: "" }] }))[0]).toContain(".sh scripts only");
    expect(hasDataTools("influxdb")).toBe(false);
    expect(hasDataTools("postgres")).toBe(true);
  });
});
