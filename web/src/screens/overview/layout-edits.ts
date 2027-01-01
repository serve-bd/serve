import { type Column, type DashboardLayout, type DashboardRow, type InnerRow, type Item, layoutId, newColumn, type Widget } from "@/lib/dashboard";

/* ------------------------------------------------------------------ layout changes */

type Loc = { columnId: string; index: number };

export type Drag = { kind: "widget" | "inner" | "row"; id: string } | null;

export type Drop = { at: Loc } | { row: number } | { newRow: number } | null;

/** Apply `fn` to every column, inner rows' columns included (`inner` tells which). */
function mapColumns(layout: DashboardLayout, fn: (c: Column, inner: boolean) => Column): DashboardLayout {
  return {
    ...layout,
    rows: layout.rows.map((r) => ({
      ...r,
      columns: r.columns.map((c) =>
        fn({ ...c, items: c.items.map((it) => (it.kind === "row" ? { ...it, columns: it.columns.map((ic) => fn(ic, true) as Column<Widget>) } : it)) }, false),
      ),
    })),
  };
}

function innerColumnIds(layout: DashboardLayout) {
  const ids = new Set<string>();
  mapColumns(layout, (c, inner) => {
    if (inner) ids.add(c.id);
    return c;
  });
  return ids;
}

export function findItem(layout: DashboardLayout, id: string): { item: Item; columnId: string; index: number } | null {
  let found: { item: Item; columnId: string; index: number } | null = null;
  mapColumns(layout, (c) => {
    const index = c.items.findIndex((it) => it.id === id);
    if (index >= 0) found = { item: c.items[index], columnId: c.id, index };
    return c;
  });
  return found;
}

export function removeItem(layout: DashboardLayout, id: string): DashboardLayout {
  return mapColumns(layout, (c) => ({ ...c, items: c.items.filter((it) => it.id !== id) }));
}

/** Put `item` at `loc`. A row never goes inside another row's column. */
export function insertItem(layout: DashboardLayout, loc: Loc, item: Item): DashboardLayout {
  if (item.kind === "row" && innerColumnIds(layout).has(loc.columnId)) return layout;
  return mapColumns(layout, (c) => {
    if (c.id !== loc.columnId) return c;
    const items = [...c.items];
    items.splice(Math.max(0, Math.min(loc.index, items.length)), 0, item);
    return { ...c, items };
  });
}

export function moveItem(layout: DashboardLayout, id: string, to: Loc): DashboardLayout {
  const from = findItem(layout, id);
  if (!from) return layout;
  if (from.item.kind === "row" && innerColumnIds(layout).has(to.columnId)) return layout;
  // Indexes after the old place shift by one once it is gone.
  const index = from.columnId === to.columnId && from.index < to.index ? to.index - 1 : to.index;
  return insertItem(removeItem(layout, id), { columnId: to.columnId, index }, from.item);
}

export function patchItem(layout: DashboardLayout, id: string, patch: Partial<Widget> | Partial<InnerRow>): DashboardLayout {
  return mapColumns(layout, (c) => ({ ...c, items: c.items.map((it) => (it.id === id ? ({ ...it, ...patch } as Item) : it)) }));
}

export const patchColumn = (layout: DashboardLayout, id: string, patch: Partial<Column>) => mapColumns(layout, (c) => (c.id === id ? { ...c, ...patch } : c));

/** Change how many columns there are. Items of removed columns move to the last one kept. */
export function setColumnCount<T extends Item>(columns: Column<T>[], n: number): Column<T>[] {
  if (n >= columns.length) return [...columns, ...Array.from({ length: n - columns.length }, () => newColumn<T>())];
  const kept = columns.slice(0, n);
  const moved = columns.slice(n).flatMap((c) => c.items);
  return kept.map((c, i) => (i === n - 1 ? { ...c, items: [...c.items, ...moved] } : c));
}

export const patchRow = (layout: DashboardLayout, id: string, patch: Partial<DashboardRow>): DashboardLayout => ({
  ...layout,
  rows: layout.rows.map((r) => (r.id === id ? { ...r, ...patch } : r)),
});

export function moveRow(layout: DashboardLayout, id: string, index: number): DashboardLayout {
  const from = layout.rows.findIndex((r) => r.id === id);
  if (from < 0) return layout;
  const rows = [...layout.rows];
  const [row] = rows.splice(from, 1);
  rows.splice(from < index ? index - 1 : index, 0, row);
  return { ...layout, rows };
}

/** A copy with new ids, so it saves as a second widget or row. */
export function cloneItem(item: Item): Item {
  if (item.kind === "widget")
    return { ...item, id: layoutId(), options: { ...item.options, links: item.options.links?.map((l) => ({ ...l })), projectIds: item.options.projectIds?.slice() } };
  return { ...item, id: layoutId(), columns: item.columns.map((c) => ({ ...c, id: layoutId(), items: c.items.map((w) => cloneItem(w) as Widget) })) };
}

/** The nearest scrolling box around `el`, for scrolling while dragging near the window's edge. */
export function scrollParent(el: HTMLElement | null): HTMLElement {
  for (let n = el?.parentElement; n; n = n.parentElement) {
    const overflow = getComputedStyle(n).overflowY;
    if ((overflow === "auto" || overflow === "scroll") && n.scrollHeight > n.clientHeight) return n;
  }
  return (document.scrollingElement as HTMLElement) ?? document.documentElement;
}

const half = (el: HTMLElement, y: number) => {
  const rect = el.getBoundingClientRect();
  return y < rect.top + rect.height / 2;
};

/**
 * Where a drop at (x, y) lands, read from data attributes on the page. Rows can't go inside
 * an inner row, so for those the search climbs out of inner columns.
 */
export function dropAt(x: number, y: number, kind: NonNullable<Drag>["kind"]): Drop {
  const el = document.elementFromPoint(x, y) as HTMLElement | null;
  if (!el) return null;
  if (kind === "row") {
    const row = el.closest<HTMLElement>("[data-row-index]");
    if (!row) return null;
    const i = Number(row.dataset.rowIndex);
    return { row: half(row, y) ? i : i + 1 };
  }
  const newRow = el.closest<HTMLElement>("[data-new-row]");
  if (newRow) return { newRow: Number(newRow.dataset.newRow) };
  const outer = (found: HTMLElement | null, attr: string) => {
    let n = found;
    while (n && kind === "inner" && n.dataset.inner === "1") n = n.parentElement?.closest<HTMLElement>(attr) ?? null;
    return n;
  };
  const item = outer(el.closest<HTMLElement>("[data-item]"), "[data-item]");
  const column = outer(el.closest<HTMLElement>("[data-column]"), "[data-column]");
  // The deeper of the two wins: a column's empty space inside an inner row is that column.
  if (column && (!item || item.contains(column))) return { at: { columnId: column.dataset.column ?? "", index: Number(column.dataset.count) } };
  if (item) {
    const i = Number(item.dataset.index);
    return { at: { columnId: item.dataset.columnId ?? "", index: half(item, y) ? i : i + 1 } };
  }
  return null;
}
