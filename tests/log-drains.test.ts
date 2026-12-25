import { describe, expect, it } from "vitest";
import { cloudwatchRegion, cloudwatchUrl, signingRegion } from "@/lib/cloudwatch";
import { servicesCsv, vectorConfig } from "@/server/log-drains/config";

const rows = [{ serviceId: "s1", organizationId: "o1", projectId: "p1", project: 'Shop, "main"', environment: "production", service: "api", type: "app" }];

describe("servicesCsv", () => {
  it("quotes cells with commas and quotes", () => {
    expect(servicesCsv(rows)).toBe('service_id,organization_id,project_id,project,environment,service,type\ns1,o1,p1,"Shop, ""main""",production,api,app\n');
  });
});

describe("vectorConfig", () => {
  const csv = servicesCsv(rows);
  const config = JSON.parse(
    vectorConfig(
      "web-1",
      [
        { id: "d1", organizationId: "o1", kind: "http", url: "https://in.example.com", header: { name: "Authorization", value: "Bearer x" }, projectIds: null, serviceIds: ["s1"] },
        { id: "d2", organizationId: "o2", kind: "loki", url: "https://loki.example.com/loki/api/v1/push", username: "u", password: "p", projectIds: ["p9"] },
      ],
      csv,
    ),
  );

  it("sends each drain only its own organization's lines, and its projects", () => {
    expect(config.transforms.drain_d1.condition).toBe('.organization_id == "o1" && includes(["s1"], .service_id)');
    expect(config.transforms.drain_d2.condition).toBe('.organization_id == "o2" && includes(["p9"], .project_id)');
  });

  it("sends picked projects and picked services together", () => {
    const one = JSON.parse(vectorConfig("web-1", [{ id: "d3", organizationId: "o1", kind: "http", url: "https://x.example.com", projectIds: ["p1"], serviceIds: ["s9"] }], csv));
    expect(one.transforms.drain_d3.condition).toBe('.organization_id == "o1" && (includes(["p1"], .project_id) || includes(["s9"], .service_id))');
    const only = JSON.parse(vectorConfig("web-1", [{ id: "d4", organizationId: "o1", kind: "http", url: "https://x.example.com", projectIds: null, serviceIds: ["s9"] }], csv));
    expect(only.transforms.drain_d4.condition).toBe('.organization_id == "o1" && includes(["s9"], .service_id)');
  });

  it("sends nothing for a drain with nothing picked", () => {
    const none = JSON.parse(vectorConfig("web-1", [{ id: "d5", organizationId: "o1", kind: "http", url: "https://x.example.com", projectIds: null, serviceIds: null }], csv));
    expect(none.transforms.drain_d5).toBeUndefined();
    expect(none.sinks.drain_d5_out).toBeUndefined();
  });

  it("writes an HTTP sink with the header and a Loki sink with basic auth", () => {
    expect(config.sinks.drain_d1_out.type).toBe("http");
    expect(config.sinks.drain_d1_out.request.headers).toEqual({ Authorization: "Bearer x" });
    expect(config.sinks.drain_d2_out.type).toBe("loki");
    expect(config.sinks.drain_d2_out.endpoint).toBe("https://loki.example.com");
    expect(config.sinks.drain_d2_out.auth).toEqual({ strategy: "basic", user: "u", password: "p" });
  });

  it("changes when the services table changes, so Vector reloads it", () => {
    const other = vectorConfig("web-1", [], servicesCsv([...rows, { ...rows[0], serviceId: "s2" }]));
    expect(other).not.toBe(vectorConfig("web-1", [], csv));
  });

  it("names the server in each line", () => {
    expect(config.transforms.serve_enrich.source).toContain('"server": "web-1"');
  });
});

describe("CloudWatch", () => {
  const drain = { id: "d6", organizationId: "o1", kind: "cloudwatch" as const, projectIds: ["p1"], username: "AKIA", password: "s" };
  const sink = (d: Partial<Parameters<typeof vectorConfig>[1][number]>) =>
    JSON.parse(vectorConfig("web-1", [{ ...drain, url: cloudwatchUrl("eu-west-1"), ...d }], "")).sinks.drain_d6_out;

  it("takes the region from the address, and keeps another address as the endpoint", () => {
    expect(sink({})).toMatchObject({ region: "eu-west-1", group_name: "serve" });
    expect(sink({}).endpoint).toBeUndefined();
    expect(sink({ url: "http://localstack:4566/" })).toMatchObject({ region: "us-east-1", endpoint: "http://localstack:4566" });
    expect(signingRegion("https://vpce-1-a.logs.eu-north-1.vpce.amazonaws.com")).toBe("eu-north-1");
    expect(cloudwatchRegion(cloudwatchUrl("cn-north-1"))).toBe("cn-north-1");
  });

  it("never falls back to the machine's own AWS role", () => {
    expect(sink({ password: null })).toBeUndefined();
    expect(sink({ username: null })).toBeUndefined();
  });
});
