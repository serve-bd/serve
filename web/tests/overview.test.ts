import { expect, test } from "vitest";
import { defaultLayout } from "@/lib/dashboard";
import { type OverviewData, overviewProps } from "@/pages/widgets";

const data = (status: string) =>
  ({
    layout: defaultLayout(),
    data: {
      userName: "Ann",
      canCreate: true,
      projects: [{ id: "p", name: "Shop", services: [{ id: "s", name: "web", status }] }],
      servers: [],
      deployments: [],
      buckets: [],
      more: { traffic: {} },
    },
  }) as unknown as OverviewData;

test("without trouble, the widget for it takes no space", () => {
  expect(overviewProps(data("running")).nodes.attentionw).toBeNull();
  expect(overviewProps(data("crashed")).nodes.attentionw).not.toBeNull();
});
