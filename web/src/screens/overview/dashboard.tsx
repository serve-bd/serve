import * as React from "react";
import { showError } from "@/hooks/use-action";
import { createPortal } from "react-dom";
import { Check, GripVertical, LayoutDashboard, Loader2, RotateCcw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { useRouter } from "@/lib/navigation";
import { type Column, type DashboardLayout, type DashboardRow, defaultLayout, type Item, layoutId, newColumn, newInnerRow, newWidget } from "@/lib/dashboard";
import { cn } from "@/lib/utils";
import { resetDashboard, saveDashboard } from "@/actions/dashboard";
import { type Choices, type EditApi, NewRowDrop, EditRow, AddRowMenu } from "./edit-rows";
import { type Drag, type Drop, moveRow, moveItem, findItem, removeItem, scrollParent, dropAt, insertItem, patchItem } from "./layout-edits";
import { AddWidgetDialog, WidgetSettings } from "./widget-dialogs";

/* ------------------------------------------------------------------ editing state */

type Editing = { editing: boolean; setEditing: (v: boolean) => void; bar: HTMLElement | null; setBar: (el: HTMLElement | null) => void };

const EditingContext = React.createContext<Editing>({ editing: false, setEditing: () => {}, bar: null, setBar: () => {} });

/** Holds whether the overview is being customized, for the header button and the layout. */
export function DashboardProvider({ children }: { children: React.ReactNode }) {
  const [editing, setEditing] = React.useState(false);
  const [bar, setBar] = React.useState<HTMLElement | null>(null);
  const value = React.useMemo(() => ({ editing, setEditing, bar, setBar }), [editing, bar]);
  return <EditingContext.Provider value={value}>{children}</EditingContext.Provider>;
}

/** The header's button. While customizing, its place holds the layout's Reset and Done (see EditBar). */
export function CustomizeButton() {
  const { editing, setEditing, setBar } = React.useContext(EditingContext);
  if (editing) return <div ref={setBar} className="flex items-center gap-2" />;
  return (
    <Button variant="ghost" size="sm" onClick={() => setEditing(true)}>
      <LayoutDashboard /> Customize
    </Button>
  );
}

/* ------------------------------------------------------------------ viewing */

/** Columns side by side on wide screens (inner rows: from tablets up), stacked on phones. Each stacks on its own. */
function ViewColumns({ columns, nodes, inner }: { columns: Column[]; nodes: Record<string, React.ReactNode>; inner?: boolean }) {
  return (
    <div className={cn("flex flex-col gap-6", inner ? "sm:flex-row" : "lg:flex-row")}>
      {columns.map((c) => (
        <div key={c.id} style={{ flexGrow: c.width }} className={cn("flex min-w-0 flex-col gap-6", inner ? "sm:basis-0" : "lg:basis-0")}>
          {c.items.map((it) => (
            <ViewItem key={it.id} item={it} nodes={nodes} />
          ))}
        </div>
      ))}
    </div>
  );
}

const shows = (item: Item, nodes: Record<string, React.ReactNode>): boolean =>
  item.kind === "widget" ? nodes[item.id] != null : item.columns.some((c) => c.items.some((w) => shows(w, nodes)));

function ViewItem({ item, nodes }: { item: Item; nodes: Record<string, React.ReactNode> }) {
  if (!shows(item, nodes)) return null;
  if (item.kind === "widget") return <div className={cn("min-w-0", item.fill && "flex flex-1 flex-col [&>*]:flex-1")}>{nodes[item.id]}</div>;
  return (
    <section className="flex min-w-0 flex-col gap-3">
      {item.title && <h3 className="text-sm font-medium text-fg-2">{item.title}</h3>}
      <ViewColumns columns={item.columns} nodes={nodes} inner />
    </section>
  );
}

export function Dashboard({ initial, nodes, projects, services, servers }: { initial: DashboardLayout; nodes: Record<string, React.ReactNode> } & Choices) {
  const { editing, setEditing, bar } = React.useContext(EditingContext);
  const router = useRouter();
  const confirm = useConfirm();
  const [layout, setLayout] = React.useState(initial);
  const [saving, setSaving] = React.useState<"idle" | "saving" | "saved" | "error">("idle");
  const [drag, setDrag] = React.useState<Drag>(null);
  const [drop, setDrop] = React.useState<Drop>(null);
  const [settingsFor, setSettingsFor] = React.useState<string | null>(null);
  const [addTo, setAddTo] = React.useState<{ columnId: string; inner: boolean } | null>(null);
  const [, startRefresh] = React.useTransition();

  // Every change saves on its own, then the page refreshes so new widgets get their content.
  const saved = React.useRef(JSON.stringify(initial));
  React.useEffect(() => {
    const json = JSON.stringify(layout);
    if (json === saved.current) return;
    setSaving("saving");
    const t = setTimeout(async () => {
      const res = await saveDashboard(layout);
      if (!res.ok) {
        setSaving("error");
        showError(res.error);
        return;
      }
      saved.current = json;
      setSaving("saved");
      startRefresh(() => router.refresh());
    }, 450);
    return () => clearTimeout(t);
  }, [layout, router]);

  const change = React.useCallback((fn: (l: DashboardLayout) => DashboardLayout) => setLayout(fn), []);
  const rootRef = React.useRef<HTMLDivElement>(null);
  const [ghost, setGhost] = React.useState<{ x: number; y: number; label: string } | null>(null);

  const reset = async () => {
    const ok = await confirm({
      title: "Reset your overview?",
      description: "Your rows and widgets go back to the default layout. Notes and shortcuts you wrote are removed.",
      confirmLabel: "Reset",
      danger: true,
    });
    if (!ok) return;
    const res = await resetDashboard();
    if (!res.ok) return showError(res.error);
    const fresh = defaultLayout();
    saved.current = JSON.stringify(fresh);
    setLayout(fresh);
    setSaving("saved");
    startRefresh(() => router.refresh());
  };

  const applyDrop = (d: NonNullable<Drag>, target: Drop) => {
    if (!target) return;
    const { id, kind } = d;
    if (kind === "row" && "row" in target) change((l) => moveRow(l, id, target.row));
    else if (kind !== "row" && "at" in target) change((l) => moveItem(l, id, target.at));
    else if (kind !== "row" && "newRow" in target) {
      change((l) => {
        const found = findItem(l, id);
        if (!found) return l;
        const item = found.item;
        const row: DashboardRow =
          item.kind === "widget" ? { id: layoutId(), columns: [{ ...newColumn(), items: [item] }] } : { id: layoutId(), title: item.title, columns: item.columns };
        const rows = [...removeItem(l, id).rows];
        rows.splice(target.newRow, 0, row);
        return { ...l, rows };
      });
    }
  };

  // Dragging with pointer events, not the browser's drag and drop: that one is unreliable on
  // some Linux desktops and does nothing on touch screens.
  const startDrag = (e: React.PointerEvent, kind: NonNullable<Drag>["kind"], id: string, label: string) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("button, input, a")) return;
    e.preventDefault();
    const start = { x: e.clientX, y: e.clientY };
    const scroller = scrollParent(rootRef.current);
    let started = false;
    let target: Drop = null;
    let pointerY = start.y;
    let frame = 0;
    const autoScroll = () => {
      const edge = 72;
      const dy = pointerY < edge ? -(edge - pointerY) / 3 : pointerY > window.innerHeight - edge ? (pointerY - (window.innerHeight - edge)) / 3 : 0;
      if (dy) scroller.scrollBy(0, dy);
      frame = requestAnimationFrame(autoScroll);
    };
    const move = (ev: PointerEvent) => {
      pointerY = ev.clientY;
      if (!started) {
        if (Math.hypot(ev.clientX - start.x, ev.clientY - start.y) < 5) return;
        started = true;
        setDrag({ kind, id });
        document.body.style.userSelect = "none";
        frame = requestAnimationFrame(autoScroll);
      }
      setGhost({ x: ev.clientX, y: ev.clientY, label });
      target = dropAt(ev.clientX, ev.clientY, kind);
      setDrop(target);
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      cancelAnimationFrame(frame);
      document.body.style.userSelect = "";
      if (started) applyDrop({ kind, id }, target);
      setDrag(null);
      setDrop(null);
      setGhost(null);
    };
    const cancel = () => {
      target = null;
      up();
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
  };

  const api: EditApi = { nodes, drag, drop, startDrag, change, openSettings: setSettingsFor, openAdd: (columnId, inner) => setAddTo({ columnId, inner }) };
  const settingsWidget = settingsFor ? findItem(layout, settingsFor)?.item : undefined;
  const visibleRows = editing ? layout.rows : layout.rows.filter((r) => r.columns.some((c) => c.items.some((it) => shows(it, nodes))));
  const newRowDrops = drag !== null && drag.kind !== "row";

  return (
    <div ref={rootRef} className={cn("relative flex flex-col", editing ? "gap-3" : "gap-8")}>
      {ghost && (
        <div
          aria-hidden
          className="pointer-events-none fixed z-50 flex items-center gap-1.5 rounded-lg border border-primary bg-surface px-2.5 py-1.5 text-xs font-medium text-fg shadow-lg"
          style={{ left: ghost.x + 14, top: ghost.y + 10 }}
        >
          <GripVertical className="size-3.5 text-faint" /> {ghost.label}
        </div>
      )}
      {editing && <NewRowDrop index={0} active={newRowDrops} over={drop !== null && "newRow" in drop && drop.newRow === 0} />}
      {visibleRows.map((row, rowIndex) => (
        <React.Fragment key={row.id}>
          {editing ? (
            <EditRow row={row} index={rowIndex} total={layout.rows.length} api={api} />
          ) : (
            <section className="flex flex-col gap-3">
              {row.title && <h2 className="font-display text-base font-medium text-fg">{row.title}</h2>}
              <ViewColumns columns={row.columns} nodes={nodes} />
            </section>
          )}
          {editing && <NewRowDrop index={rowIndex + 1} active={newRowDrops} over={drop !== null && "newRow" in drop && drop.newRow === rowIndex + 1} />}
        </React.Fragment>
      ))}

      {!editing && !visibleRows.length && (
        <div className="flex flex-col items-center gap-3 rounded-xl border border-dashed border-line-strong px-6 py-14 text-center">
          <p className="text-sm text-muted-foreground">Your overview is empty.</p>
          <Button size="sm" onClick={() => setEditing(true)}>
            <LayoutDashboard /> Add widgets
          </Button>
        </div>
      )}

      {editing && (
        <>
          <AddRowMenu onAdd={(cols) => change((l) => ({ ...l, rows: [...l.rows, { id: layoutId(), columns: Array.from({ length: cols }, () => newColumn()) }] }))} />
          {bar && createPortal(<EditBar saving={saving} onReset={reset} onDone={() => setEditing(false)} />, bar)}
        </>
      )}

      <AddWidgetDialog
        open={addTo !== null}
        inner={addTo?.inner ?? false}
        onOpenChange={(o) => !o && setAddTo(null)}
        onPick={(type) => {
          const target = addTo;
          setAddTo(null);
          if (!target) return;
          const loc = { columnId: target.columnId, index: Number.MAX_SAFE_INTEGER };
          if (type === "row") return change((l) => insertItem(l, loc, newInnerRow(2)));
          const w = newWidget(type);
          if (type === "project") w.options.projectId = projects[0]?.id;
          if (type === "server") w.options.serverId = servers[0]?.id;
          if (type === "service") w.options.serviceId = services[0]?.id;
          change((l) => insertItem(l, loc, w));
          // Notes and shortcuts are empty until written, so their settings open right away.
          if (type === "note" || type === "shortcuts") setSettingsFor(w.id);
        }}
      />

      {settingsWidget?.kind === "widget" && (
        <WidgetSettings
          key={settingsWidget.id}
          widget={settingsWidget}
          projects={projects}
          services={services}
          servers={servers}
          onClose={() => setSettingsFor(null)}
          onSave={(next) => {
            change((l) => patchItem(l, next.id, next));
            setSettingsFor(null);
          }}
        />
      )}
    </div>
  );
}

function EditBar({ saving, onReset, onDone }: { saving: "idle" | "saving" | "saved" | "error"; onReset: () => void; onDone: () => void }) {
  return (
    <>
      <span className="flex items-center gap-1.5 text-xs text-muted-foreground" aria-live="polite">
        {saving === "saving" ? (
          <>
            <Loader2 className="size-3 animate-spin" /> Saving
          </>
        ) : saving === "saved" ? (
          <>
            <Check className="size-3" /> Saved
          </>
        ) : saving === "error" ? (
          <span className="text-bad">Not saved</span>
        ) : (
          <span className="max-sm:hidden">Drag to move</span>
        )}
      </span>
      <Button variant="ghost" size="sm" onClick={onReset}>
        <RotateCcw /> Reset
      </Button>
      <Button variant="primary" size="sm" onClick={onDone}>
        Done
      </Button>
    </>
  );
}
