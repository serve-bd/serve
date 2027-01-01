import { expect, it } from "vitest";
import type { DashboardLayout, Item } from "@/lib/dashboard";
import { cloneItem, findItem, insertItem, moveItem, moveRow, removeItem, setColumnCount } from "@/screens/overview/layout-edits";

const widget = (id: string) => ({ kind: "widget", id, type: "projects", options: {} }) as unknown as Item;
const inner = { kind: "row", id: "inner", columns: [{ id: "deep", items: [widget("w4")] }] } as unknown as Item;
const layout = {
  rows: [
    {
      id: "r1",
      columns: [
        { id: "c1", items: [widget("w1"), widget("w2"), widget("w3")] },
        { id: "c2", items: [inner] },
      ],
    },
    { id: "r2", columns: [{ id: "c3", items: [] }] },
  ],
} as unknown as DashboardLayout;
const ids = (l: DashboardLayout, column: string) => {
  const all = l.rows.flatMap((r) => r.columns).flatMap((c) => [c, ...c.items.flatMap((i) => (i.kind === "row" ? i.columns : []))]);
  return all.find((c) => c.id === column)?.items.map((i) => i.id);
};

it("moves a widget within a column, to another and into an inner row", () => {
  expect(ids(moveItem(layout, "w1", { columnId: "c1", index: 2 }), "c1")).toEqual(["w2", "w1", "w3"]);
  expect(ids(moveItem(layout, "w3", { columnId: "c1", index: 0 }), "c1")).toEqual(["w3", "w1", "w2"]);
  const deep = moveItem(layout, "w1", { columnId: "deep", index: 1 });
  expect([ids(deep, "c1"), ids(deep, "deep")]).toEqual([
    ["w2", "w3"],
    ["w4", "w1"],
  ]);
});

it("never puts a row in an inner row", () => {
  expect(moveItem(layout, "inner", { columnId: "deep", index: 0 })).toBe(layout);
  expect(insertItem(layout, { columnId: "deep", index: 0 }, inner)).toBe(layout);
});

it("keeps the widgets of a column that goes away", () => {
  const two = setColumnCount(layout.rows[0].columns, 1);
  expect(two.map((c) => c.items.map((i) => i.id))).toEqual([["w1", "w2", "w3", "inner"]]);
  expect(setColumnCount(two, 3)).toHaveLength(3);
});

it("moves rows, removes and copies", () => {
  expect(moveRow(layout, "r1", 2).rows.map((r) => r.id)).toEqual(["r2", "r1"]);
  expect(findItem(removeItem(layout, "w4"), "w4")).toBeNull();
  const copy = cloneItem(inner);
  expect(copy.id).not.toBe("inner");
  expect(copy.kind === "row" && copy.columns[0].items[0].id).not.toBe("w4");
});
