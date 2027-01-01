import * as React from "react";
import { ArrowDown, ArrowUp, Columns2, Copy, GripVertical, Loader2, Minus, MoreHorizontal, Plus, Settings2, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { type Column, type DashboardLayout, type DashboardRow, type InnerRow, type Item, MAX_COLS, MAX_WIDTH, type Widget, WIDGETS, widgetTitle } from "@/lib/dashboard";
import { cn } from "@/lib/utils";
import { type Drag, type Drop, patchRow, setColumnCount, moveRow, patchColumn, moveItem, findItem, insertItem, cloneItem, removeItem, patchItem } from "./layout-edits";
import { WidgetIcon } from "./widget-dialogs";

/* ------------------------------------------------------------------ the layout */

export type Choices = { projects: { id: string; name: string }[]; services: { id: string; name: string }[]; servers: { id: string; name: string }[] };

export type EditApi = {
  nodes: Record<string, React.ReactNode>;
  drag: Drag;
  drop: Drop;
  startDrag: (e: React.PointerEvent, kind: NonNullable<Drag>["kind"], id: string, label: string) => void;
  change: (fn: (l: DashboardLayout) => DashboardLayout) => void;
  openSettings: (id: string) => void;
  openAdd: (columnId: string, inner: boolean) => void;
};

/* ------------------------------------------------------------------ customizing */

function ColsPicker({ value, max, onChange }: { value: number; max: number; onChange: (n: number) => void }) {
  return (
    <div role="radiogroup" aria-label="Columns" className="flex flex-none items-center rounded-lg border border-line bg-surface p-0.5">
      {Array.from({ length: max }, (_, i) => i + 1).map((n) => (
        <button
          key={n}
          type="button"
          role="radio"
          aria-checked={value === n}
          title={`${n} ${n === 1 ? "column" : "columns"}`}
          onClick={() => onChange(n)}
          className={cn("flex h-6 items-center gap-[2px] rounded-md px-1.5 transition-colors", value === n ? "bg-surface-2 text-fg" : "text-faint hover:text-fg")}
        >
          {Array.from({ length: n }, (_, j) => (
            <span key={j} className="h-3 w-[5px] rounded-[2px] bg-current" />
          ))}
        </button>
      ))}
    </div>
  );
}

export function EditRow({ row, index, total, api }: { row: DashboardRow; index: number; total: number; api: EditApi }) {
  const ref = React.useRef<HTMLElement>(null);
  const { drag, drop, change } = api;
  const rowDrop = drag?.kind === "row" && drop && "row" in drop ? (drop.row === index ? "before" : drop.row === index + 1 ? "after" : null) : null;
  return (
    <section
      ref={ref}
      aria-label={`Row ${index + 1}`}
      data-row-index={index}
      className={cn(
        "relative flex flex-col gap-2 rounded-xl border border-dashed border-line-strong bg-surface-2/40 p-2 transition-[box-shadow,opacity] sm:p-3",
        drag?.kind === "row" && drag.id === row.id && "opacity-50",
        rowDrop === "before" && "shadow-[0_-3px_0_0_var(--primary)]",
        rowDrop === "after" && "shadow-[0_3px_0_0_var(--primary)]",
      )}
    >
      <header className="flex flex-wrap items-center gap-2">
        <span
          onPointerDown={(e) => api.startDrag(e, "row", row.id, row.title || `Row ${index + 1}`)}
          title="Drag to move this row"
          className="flex h-7 flex-none cursor-grab touch-none items-center gap-1 rounded-md px-1 text-xs font-medium text-muted-foreground hover:bg-hover active:cursor-grabbing"
        >
          <GripVertical className="size-3.5" /> Row {index + 1}
        </span>
        <ColsPicker value={row.columns.length} max={MAX_COLS} onChange={(n) => change((l) => patchRow(l, row.id, { columns: setColumnCount(row.columns, n) }))} />
        <RowTitle row={row} onChange={(title) => change((l) => patchRow(l, row.id, { title: title.trim() || undefined }))} />
        <span className="ml-auto flex items-center gap-0.5">
          <Button variant="ghost" size="icon-sm" title="Move row up" disabled={index === 0} onClick={() => change((l) => moveRow(l, row.id, index - 1))}>
            <ArrowUp />
          </Button>
          <Button variant="ghost" size="icon-sm" title="Move row down" disabled={index === total - 1} onClick={() => change((l) => moveRow(l, row.id, index + 2))}>
            <ArrowDown />
          </Button>
          <Button variant="ghost" size="icon-sm" title="Remove row" onClick={() => change((l) => ({ ...l, rows: l.rows.filter((r) => r.id !== row.id) }))}>
            <Trash2 />
          </Button>
        </span>
      </header>
      <EditColumns columns={row.columns} api={api} />
    </section>
  );
}

function EditColumns({ columns, api, inner }: { columns: Column[]; api: EditApi; inner?: boolean }) {
  return (
    <div className={cn("flex flex-col gap-3", inner ? "sm:flex-row" : "lg:flex-row")}>
      {columns.map((c, i) => (
        <EditColumn key={c.id} column={c} siblings={columns.length} resizable={i < columns.length - 1} api={api} inner={inner} />
      ))}
    </div>
  );
}

function EditColumn({ column, siblings, resizable, api, inner }: { column: Column; siblings: number; resizable: boolean; api: EditApi; inner?: boolean }) {
  const { drag, drop, change } = api;
  const ref = React.useRef<HTMLDivElement>(null);
  const [preview, setPreview] = React.useState<number | null>(null);
  const width = preview ?? column.width;

  // Drag the right edge: each step of one column's current share adds or takes one unit of width.
  const startResize = (e: React.PointerEvent) => {
    e.preventDefault();
    const el = ref.current;
    if (!el) return;
    const unit = el.getBoundingClientRect().width / column.width;
    const startX = e.clientX;
    let next = column.width;
    const move = (ev: PointerEvent) => {
      next = Math.max(1, Math.min(MAX_WIDTH, Math.round(column.width + (ev.clientX - startX) / unit)));
      setPreview(next);
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      setPreview(null);
      if (next !== column.width) change((l) => patchColumn(l, column.id, { width: next }));
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };
  // A row can't be dropped into an inner row's column; let the event reach the row around it.
  const accepts = drag !== null && drag.kind !== "row" && !(inner && drag.kind === "inner");
  const target = drop && "at" in drop && drop.at.columnId === column.id ? drop.at.index : null;
  return (
    <div
      ref={ref}
      style={{ flexGrow: width }}
      data-column={column.id}
      data-count={column.items.length}
      data-inner={inner ? "1" : undefined}
      className={cn(
        "relative flex min-w-0 flex-col gap-3 rounded-xl p-1.5",
        preview !== null && "ring-2 ring-primary",
        inner ? "sm:basis-0" : "lg:basis-0",
        "bg-[repeating-linear-gradient(135deg,transparent_0_6px,color-mix(in_oklab,var(--border)_55%,transparent)_6px_7px)]",
      )}
    >
      {resizable && (
        <span
          role="separator"
          aria-orientation="vertical"
          title="Drag to change the width"
          onPointerDown={startResize}
          className={cn("group/handle absolute top-0 -right-3 bottom-0 z-10 w-3 cursor-col-resize items-center justify-center", inner ? "hidden sm:flex" : "hidden lg:flex")}
        >
          <span className={cn("h-10 w-1 rounded-full bg-line-strong transition-colors group-hover/handle:bg-primary", preview !== null && "bg-primary")} />
        </span>
      )}
      {siblings > 1 && (
        <div className={cn("items-center justify-between gap-2 px-1 text-xs text-faint", inner ? "hidden sm:flex" : "hidden lg:flex")}>
          <span>Width</span>
          <span className="flex items-center gap-0.5 rounded-md border border-line bg-surface">
            <button
              type="button"
              title="Narrower"
              disabled={column.width <= 1}
              onClick={() => change((l) => patchColumn(l, column.id, { width: column.width - 1 }))}
              className="flex size-5 items-center justify-center rounded text-muted-foreground hover:bg-hover hover:text-fg disabled:opacity-30"
            >
              <Minus className="size-3" />
            </button>
            <span className="w-3 text-center font-mono text-fg-2 tabular-nums">{width}</span>
            <button
              type="button"
              title="Wider"
              disabled={column.width >= MAX_WIDTH}
              onClick={() => change((l) => patchColumn(l, column.id, { width: column.width + 1 }))}
              className="flex size-5 items-center justify-center rounded text-muted-foreground hover:bg-hover hover:text-fg disabled:opacity-30"
            >
              <Plus className="size-3" />
            </button>
          </span>
        </div>
      )}
      {column.items.map((it, i) => {
        const side = target === i ? "before" : target === i + 1 && i === column.items.length - 1 ? "after" : null;
        const place = { "data-item": "", "data-index": i, "data-column-id": column.id, "data-inner": inner ? "1" : undefined };
        const moves = {
          up: i > 0 ? () => change((l) => moveItem(l, it.id, { columnId: column.id, index: i - 1 })) : undefined,
          down: i < column.items.length - 1 ? () => change((l) => moveItem(l, it.id, { columnId: column.id, index: i + 2 })) : undefined,
        };
        return it.kind === "widget" ? (
          <EditWidget key={it.id} widget={it} api={api} side={side} place={place} moves={moves} />
        ) : (
          <EditInnerRow key={it.id} row={it} api={api} side={side} place={place} moves={moves} />
        );
      })}
      <button
        type="button"
        onClick={() => api.openAdd(column.id, Boolean(inner))}
        className={cn(
          "flex min-h-12 items-center justify-center gap-2 rounded-lg border border-dashed border-line-strong bg-bg/40 text-xs font-medium text-muted-foreground transition-colors hover:border-fg/30 hover:bg-hover/50 hover:text-fg",
          target === column.items.length && column.items.length === 0 && "border-primary bg-primary/5 text-fg",
        )}
      >
        <Plus className="size-3.5" /> {accepts ? "Drop here" : "Add"}
      </button>
    </div>
  );
}

type Moves = { up?: () => void; down?: () => void };

const sideClass = (side: "before" | "after" | null) => (side === "before" ? "shadow-[0_-3px_0_0_var(--primary)]" : side === "after" ? "shadow-[0_3px_0_0_var(--primary)]" : "");

function ItemMenu({ item, moves, api, onSettings }: { item: Item; moves: Moves; api: EditApi; onSettings?: () => void }) {
  return (
    <Menu>
      <MenuTrigger render={<Button variant="ghost" size="icon-sm" title="More" />}>
        <MoreHorizontal />
      </MenuTrigger>
      <MenuContent>
        {onSettings && (
          <MenuItem onClick={onSettings}>
            <Settings2 /> Settings
          </MenuItem>
        )}
        <MenuItem disabled={!moves.up} onClick={moves.up}>
          <ArrowUp /> Move up
        </MenuItem>
        <MenuItem disabled={!moves.down} onClick={moves.down}>
          <ArrowDown /> Move down
        </MenuItem>
        <MenuSeparator />
        <MenuItem
          onClick={() =>
            api.change((l) => {
              const found = findItem(l, item.id);
              return found ? insertItem(l, { columnId: found.columnId, index: found.index + 1 }, cloneItem(found.item)) : l;
            })
          }
        >
          <Copy /> Duplicate
        </MenuItem>
        <MenuItem danger onClick={() => api.change((l) => removeItem(l, item.id))}>
          <Trash2 /> Remove
        </MenuItem>
      </MenuContent>
    </Menu>
  );
}

type Place = Record<string, string | number | undefined>;

function EditInnerRow({ row, api, side, place, moves }: { row: InnerRow; api: EditApi; side: "before" | "after" | null; place: Place; moves: Moves }) {
  const ref = React.useRef<HTMLDivElement>(null);
  return (
    <div
      ref={ref}
      {...place}
      className={cn(
        "flex flex-col gap-2 rounded-xl border border-line-strong bg-surface-2/60 p-1.5 transition-[opacity,box-shadow]",
        api.drag?.id === row.id && "opacity-40",
        sideClass(side),
      )}
    >
      <div className="flex flex-wrap items-center gap-1.5">
        <span
          onPointerDown={(e) => {
            e.stopPropagation();
            api.startDrag(e, "inner", row.id, row.title || "Row");
          }}
          title="Drag to move"
          className="flex h-7 flex-none cursor-grab touch-none items-center gap-1 rounded-md px-1 text-xs font-medium text-muted-foreground hover:bg-hover active:cursor-grabbing"
        >
          <GripVertical className="size-3.5" /> <Columns2 className="size-3.5" />
        </span>
        <ColsPicker value={row.columns.length} max={3} onChange={(n) => api.change((l) => patchItem(l, row.id, { columns: setColumnCount(row.columns, n) }))} />
        <RowTitle row={row} onChange={(title) => api.change((l) => patchItem(l, row.id, { title: title.trim() || undefined }))} />
        <span className="ml-auto">
          <ItemMenu item={row} moves={moves} api={api} />
        </span>
      </div>
      <EditColumns columns={row.columns} api={api} inner />
    </div>
  );
}

function EditWidget({ widget: w, api, side, place, moves }: { widget: Widget; api: EditApi; side: "before" | "after" | null; place: Place; moves: Moves }) {
  const ref = React.useRef<HTMLDivElement>(null);
  const node = api.nodes[w.id];
  const loaded = w.id in api.nodes;
  return (
    <div
      ref={ref}
      {...place}
      className={cn(
        "group/edit flex min-w-0 flex-col gap-1.5 rounded-xl transition-[opacity,box-shadow]",
        w.fill && "flex-1",
        api.drag?.id === w.id && "opacity-40",
        sideClass(side),
      )}
    >
      <div
        onPointerDown={(e) => api.startDrag(e, "widget", w.id, widgetTitle(w))}
        className="flex h-8 cursor-grab touch-none items-center gap-1.5 rounded-lg border border-line bg-surface-2 pr-0.5 pl-2 transition-colors group-hover/edit:border-line-strong active:cursor-grabbing"
        title="Drag to move"
      >
        <GripVertical className="size-3.5 flex-none text-faint" />
        <WidgetIcon type={w.type} className="size-3.5 flex-none text-muted-foreground" />
        <span className="min-w-0 flex-1 truncate text-xs font-medium text-fg-2">{widgetTitle(w)}</span>
        <Button variant="ghost" size="icon-sm" title="Widget settings" onClick={() => api.openSettings(w.id)}>
          <Settings2 />
        </Button>
        <ItemMenu item={w} moves={moves} api={api} />
      </div>
      <div className={cn("pointer-events-none flex min-h-0 flex-col select-none", w.fill && "flex-1 [&>*]:flex-1")} inert>
        {!loaded ? (
          <div className="flex min-h-20 flex-1 items-center justify-center gap-2 text-xs text-faint">
            <Loader2 className="size-3.5 animate-spin" /> Loading…
          </div>
        ) : node == null ? (
          <div className="flex min-h-20 flex-1 items-center justify-center rounded-lg border border-dashed border-line px-4 py-5 text-center text-xs leading-relaxed text-muted-foreground">
            {WIDGETS[w.type].emptyHint ?? "Nothing to show right now."}
          </div>
        ) : (
          node
        )}
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------ smaller parts */

/** The row's heading, typed in place. Saved when the field loses focus or on Enter. */
function RowTitle({ row, onChange }: { row: { title?: string }; onChange: (title: string) => void }) {
  const [value, setValue] = React.useState(row.title ?? "");
  React.useEffect(() => setValue(row.title ?? ""), [row.title]);
  const commit = () => value.trim() !== (row.title ?? "") && onChange(value);
  return (
    <input
      aria-label="Row title"
      value={value}
      maxLength={60}
      placeholder="Add a row title"
      onChange={(e) => setValue(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") e.currentTarget.blur();
        if (e.key === "Escape") {
          setValue(row.title ?? "");
          e.currentTarget.blur();
        }
      }}
      className="h-7 min-w-0 flex-1 rounded-md border border-transparent bg-transparent px-2 font-display text-sm font-medium text-fg outline-none placeholder:font-sans placeholder:text-sm placeholder:font-normal placeholder:text-faint hover:border-line focus:border-primary focus:bg-surface sm:max-w-xs"
    />
  );
}

/** A slot between rows. Always there while customizing, so nothing moves when a drag starts. */
export function NewRowDrop({ index, active, over }: { index: number; active: boolean; over: boolean }) {
  return (
    <div
      data-new-row={active ? index : undefined}
      aria-hidden
      className={cn(
        "-my-1.5 flex h-6 items-center justify-center rounded-lg border border-dashed text-xs font-medium transition-colors",
        over ? "border-primary bg-primary/5 text-fg" : active ? "border-line-strong text-faint" : "border-transparent text-transparent",
      )}
    >
      New row
    </div>
  );
}

export function AddRowMenu({ onAdd }: { onAdd: (cols: number) => void }) {
  return (
    <Menu>
      <MenuTrigger
        render={
          <button
            type="button"
            className="flex h-12 items-center justify-center gap-2 rounded-xl border border-dashed border-line-strong text-sm font-medium text-muted-foreground transition-colors hover:border-fg/30 hover:bg-hover/50 hover:text-fg"
          />
        }
      >
        <Plus className="size-4" /> Add row
      </MenuTrigger>
      <MenuContent align="center">
        {Array.from({ length: MAX_COLS }, (_, i) => i + 1).map((n) => (
          <MenuItem key={n} onClick={() => onAdd(n)}>
            <span className="flex w-8 gap-[2px]" aria-hidden>
              {Array.from({ length: n }, (_, j) => (
                <span key={j} className="h-3 flex-1 rounded-[2px] bg-fg/40" />
              ))}
            </span>
            {n} {n === 1 ? "column" : "columns"}
          </MenuItem>
        ))}
      </MenuContent>
    </Menu>
  );
}
