import { BaseEdge, EdgeLabelRenderer, type EdgeProps, type EdgeTypes, getBezierPath, type Edge, MarkerType } from "@xyflow/react";
import { AlertTriangle } from "lucide-react";
import { engineColors } from "@/components/service-icon";
import type { ServiceCardData } from "@/lib/api-types";
import { cn } from "@/lib/utils";

type UseEdge = Edge<{ variables: string[]; kind: "local" | "private" | "broken"; color: string; label: "none" | "short" | "full" }, "uses">;

/** Colors for lines to services without an engine color, picked by the service so a line keeps its color. */
const LINE_PALETTE = ["#0ea5e9", "#a855f7", "#f59e0b", "#14b8a6", "#ec4899", "#84cc16", "#6366f1", "#f97316"];

/** A line takes the color of the service it goes to (a database its engine's), lifted a little so dark ones show on the canvas. */
function lineColor(target: ServiceCardData) {
  const base = (target.engine && engineColors[target.engine]) || LINE_PALETTE[[...target.id].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 0) % LINE_PALETTE.length];
  return `color-mix(in oklab, ${base} 78%, var(--foreground))`;
}

/** A use: the line, and a small pill with the variables it goes through, when it is pointed at or names are always shown. */
function UseEdgeView({ id, sourceX, sourceY, targetX, targetY, sourcePosition, targetPosition, data, markerEnd, style }: EdgeProps<UseEdge>) {
  const [path, labelX, labelY] = getBezierPath({ sourceX, sourceY, targetX, targetY, sourcePosition, targetPosition });
  const vars = data?.variables ?? [];
  const text = vars.length > 2 ? `${vars.slice(0, 2).join(", ")} +${vars.length - 2}` : vars.join(", ");
  // Hidden names: a broken line still says why it is broken.
  if (data?.label === "none" && data.kind !== "broken") return <BaseEdge id={id} path={path} markerEnd={markerEnd} style={style} />;
  return (
    <>
      <BaseEdge id={id} path={path} markerEnd={markerEnd} style={style} />
      <EdgeLabelRenderer>
        <div
          style={{
            transform: `translate(-50%, -50%) translate(${labelX}px, ${labelY}px)`,
            ...(data?.kind === "local" ? { color: data.color, borderColor: `color-mix(in oklab, ${data.color} 45%, transparent)` } : {}),
          }}
          title={data?.kind === "broken" ? `${vars.join(", ")}: the servers share no private network, so this name does not resolve.` : vars.join(", ")}
          className={cn(
            "nodrag nopan absolute z-10 flex items-center gap-1 rounded-xl border px-2 py-0.5 font-mono text-xs leading-4",
            // A name that shows because its line is pointed at must not take the pointer from the line.
            data?.label === "full" ? "pointer-events-none max-w-[320px]" : "pointer-events-auto max-w-[180px]",
            data?.kind === "broken"
              ? "border-bad/40 bg-[color-mix(in_oklab,var(--bad)_14%,var(--card))] text-bad"
              : data?.kind === "private"
                ? "border-primary/40 bg-surface text-primary-strong"
                : "border-line bg-surface text-muted-foreground",
          )}
        >
          {data?.kind === "broken" && <AlertTriangle className="size-3 flex-none" />}
          {data?.label === "full" ? <span className="min-w-0 whitespace-pre-line break-words">{vars.join("\n")}</span> : <span className="truncate">{text}</span>}
        </div>
      </EdgeLabelRenderer>
    </>
  );
}

export const edgeTypes: EdgeTypes = { uses: UseEdgeView };

/** What is pointed at: a card (a copy counts as its app) or one line. */
export type Focus = { service: string } | { edge: string } | null;

export function edgesOf(services: ServiceCardData[], allLabels: boolean, focus: Focus): UseEdge[] {
  const byId = new Map(services.map((s) => [s.id, s]));
  const edges: UseEdge[] = [];
  for (const s of services)
    for (const u of s.uses) {
      const target = byId.get(u.id);
      if (!target) continue;
      const kind = u.broken ? "broken" : s.serverId !== target.serverId && u.private ? "private" : "local";
      const color = kind === "broken" ? "var(--bad)" : kind === "private" ? "var(--primary)" : lineColor(target);
      const id = `${s.id}->${u.id}`;
      const lit = !!focus && ("edge" in focus ? focus.edge === id : focus.service === s.id || focus.service === u.id);
      const dim = !!focus && !lit;
      edges.push({
        id,
        type: "uses",
        source: s.id,
        target: u.id,
        animated: kind === "private",
        data: { variables: u.variables, kind, color, label: dim ? "none" : lit ? ("edge" in focus ? "full" : "short") : allLabels ? "short" : "none" },
        zIndex: lit ? 1 : 0,
        style: {
          stroke: color,
          strokeWidth: lit ? 2 : 1.5,
          strokeDasharray: kind === "broken" ? "5 4" : undefined,
          opacity: dim ? 0.12 : lit ? 1 : 0.6,
          transition: "opacity 150ms",
        },
        markerEnd: { type: MarkerType.ArrowClosed, color, width: 16, height: 16 },
      });
    }
  return edges;
}
