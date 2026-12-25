"use client";

import "@xyflow/react/dist/base.css";
import * as React from "react";
import {
  Background,
  BackgroundVariant,
  BaseEdge,
  EdgeLabelRenderer,
  type EdgeProps,
  type EdgeTypes,
  getBezierPath,
  type Edge,
  Handle,
  MarkerType,
  type Node,
  type NodeChange,
  type NodeProps,
  type NodeTypes,
  Position,
  ReactFlow,
  ReactFlowProvider,
  useNodesState,
  useReactFlow,
  ViewportPortal,
} from "@xyflow/react";
import { AlertTriangle, ArrowUpRight, Captions, CaptionsOff, Folder, HardDrive, LayoutGrid, Maximize2, Minimize2, Minus, Plus, Scan, Server as ServerIcon } from "lucide-react";
import { useRouter } from "@/hooks/use-router";
import { engineColors, ServiceIcon } from "@/components/service-icon";
import { StatusLabel } from "@/components/ui/status";
import { WaitingMark } from "./waiting-mark";
import { Tooltip } from "@/components/ui/tooltip";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { resetCanvasLayout, saveCanvasPositions } from "@/server/actions/projects";
import type { ServiceCardData } from "@/server/project-data";
import type { KeptData } from "@/server/services/kept-data";
import { cn, formatBytes } from "@/lib/utils";
import { CANVAS_FIT, useCanvasFullscreen } from "@/hooks/use-canvas-fullscreen";
import { autoLayout, CARD_H, CARD_W, cardHeight, FRAME_PAD, FRAME_TOP, keptLayout, type Pos, VOLUME_LINE_H, VOLUME_LINES } from "@/lib/canvas-layout";
import { TimeAgo } from "@/components/ui/misc";
import { KeptIcon, KeptMenu, keptLabel, useKeptActions } from "./kept-data";
import type { CardCopy } from "@/server/services/card-spread";
import { useCollapsed } from "./services/[serviceId]/variables/replica-vars";

/** A service's card, or (copy) the same app on another of its servers. */
type ServiceNode = Node<{ s: ServiceCardData; projectId: string; copy?: CardCopy }, "service" | "copy">;

const copyNodeId = (serviceId: string, serverId: string) => `copy:${serviceId}:${serverId}`;
/** Data a deleted service left behind: placed automatically, never dragged or saved. */
type KeptNode = Node<{ k: KeptData; onStart: ((k: KeptData) => void) | null; onDelete: ((k: KeptData) => void) | null }, "kept">;

const heightOf = (s: ServiceCardData) => cardHeight(s.volumes.length);
/**
 * Where a new copy card goes in its server's box: beside a row (either end), or in a new row above
 * or under the box, whichever is nearest to the app's own card and clear of every card and of the
 * other servers' boxes. Null when its server has no card yet.
 */
function copySpot(there: (Pos & { h: number })[], others: (Pos & { h: number })[], near: Pos): Pos | null {
  if (!there.length) return null;
  const GAP = 32;
  const xs = [...new Set(there.map((t) => t.x))];
  const rows = [...new Set(there.map((t) => t.y))];
  const top = Math.min(...there.map((t) => t.y)) - CARD_H - GAP;
  const bottom = Math.max(...there.map((t) => t.y + t.h)) + GAP;
  const candidates: Pos[] = [
    ...rows.flatMap((y) => {
      const row = there.filter((t) => t.y === y).map((t) => t.x);
      return [
        { x: Math.max(...row) + CARD_W + GAP, y },
        { x: Math.min(...row) - CARD_W - GAP, y },
      ];
    }),
    ...xs.flatMap((x) => [
      { x, y: bottom },
      { x, y: top },
    ]),
  ];
  const overlaps = (c: Pos, t: Pos & { h: number }, m: number, mTop: number) =>
    c.x < t.x + CARD_W + m && t.x < c.x + CARD_W + m && c.y < t.y + t.h + m && t.y - mTop < c.y + CARD_H + m;
  // Another server's box reaches FRAME_PAD around its cards and FRAME_TOP above them, and so does this one's.
  const clear = (c: Pos) => !there.some((t) => overlaps(c, t, GAP, 0)) && !others.some((t) => overlaps(c, t, GAP + FRAME_PAD * 2, FRAME_TOP));
  const far = (c: Pos) => Math.hypot(c.x - near.x, c.y - near.y);
  // Beside the other cards (a row's end) when one is clear; a new row only otherwise.
  const rowEnds = candidates.slice(0, rows.length * 2).filter(clear);
  const pool = rowEnds.length ? rowEnds : candidates.filter(clear);
  return pool.sort((a, b) => far(a) - far(b))[0] ?? null;
}

const nodeHeight = (n: ServiceNode) => (n.data.copy ? CARD_H : heightOf(n.data.s));
const serverOf = (n: ServiceNode) => n.data.copy?.serverId ?? n.data.s.serverId;

const sourceKind = (s: ServiceCardData) => (s.source && s.type === "app" ? (s.source.includes("/") && !s.source.includes(":") ? "git" : "image") : null);

/**
 * A box around each server's services, sized from where they sit now; drawn behind the cards.
 * Dragging a box moves all of its cards together.
 */
function ServerFrames({
  nodes,
  canManage,
  setNodes,
  onMoved,
  stored,
}: {
  nodes: ServiceNode[];
  canManage: boolean;
  setNodes: React.Dispatch<React.SetStateAction<ServiceNode[]>>;
  onMoved: (positions: Record<string, Pos>) => void;
  /** Places saved before. */
  stored: Record<string, Pos>;
}) {
  const flow = useReactFlow();
  const drag = React.useRef<{ ids: Set<string>; x: number; y: number; zoom: number; start: Map<string, Pos>; moved: boolean } | null>(null);
  const byServer = new Map<string, ServiceNode[]>();
  for (const n of nodes) byServer.set(serverOf(n), [...(byServer.get(serverOf(n)) ?? []), n]);
  // A drag the browser cut off: the cards go back to where they started, nothing is saved.
  const cancel = () => {
    const d = drag.current;
    drag.current = null;
    if (d?.moved) setNodes((all) => all.map((n) => (d.start.has(n.id) ? { ...n, position: d.start.get(n.id)! } : n)));
  };
  if (byServer.size < 2) return null;
  return (
    <ViewportPortal>
      {[...byServer].map(([serverId, list]) => {
        const minX = Math.min(...list.map((n) => n.position.x)) - FRAME_PAD;
        const minY = Math.min(...list.map((n) => n.position.y)) - FRAME_TOP;
        const maxX = Math.max(...list.map((n) => n.position.x + CARD_W)) + FRAME_PAD;
        const maxY = Math.max(...list.map((n) => n.position.y + nodeHeight(n))) + FRAME_PAD;
        return (
          <div
            key={serverId}
            className={cn(
              "nopan absolute rounded-3xl border border-dashed border-line-strong/70 bg-surface-2/30",
              canManage ? "pointer-events-auto cursor-grab active:cursor-grabbing" : "pointer-events-none",
            )}
            // touch-action: the browser must not take a touch drag over as a scroll.
            style={{ transform: `translate(${minX}px, ${minY}px)`, width: maxX - minX, height: maxY - minY, touchAction: "none" }}
            title={canManage ? "Drag to move this server's services" : undefined}
            onPointerDown={(e) => {
              if (!canManage || e.button !== 0) return;
              e.stopPropagation();
              e.currentTarget.setPointerCapture(e.pointerId);
              drag.current = {
                ids: new Set(list.map((n) => n.id)),
                x: e.clientX,
                y: e.clientY,
                zoom: flow.getZoom(),
                start: new Map(list.map((n) => [n.id, n.position])),
                moved: false,
              };
            }}
            onPointerMove={(e) => {
              const d = drag.current;
              if (!d) return;
              const dx = (e.clientX - d.x) / d.zoom;
              const dy = (e.clientY - d.y) / d.zoom;
              if (!d.moved && Math.abs(dx) + Math.abs(dy) < 3) return;
              d.moved = true;
              setNodes((all) => all.map((n) => (d.ids.has(n.id) ? { ...n, position: { x: Math.round(d.start.get(n.id)!.x + dx), y: Math.round(d.start.get(n.id)!.y + dy) } } : n)));
            }}
            onPointerUp={(e) => {
              const d = drag.current;
              drag.current = null;
              e.currentTarget.releasePointerCapture(e.pointerId);
              if (!d?.moved) return;
              const dx = Math.round((e.clientX - d.x) / d.zoom);
              const dy = Math.round((e.clientY - d.y) / d.zoom);
              const moved = Object.fromEntries([...d.start].map(([id, p]) => [id, { x: p.x + dx, y: p.y + dy }]));
              setNodes((all) => all.map((n) => (moved[n.id] ? { ...n, position: moved[n.id] } : n)));
              // Cards placed automatically keep their place from now on, so they never jump into the moved box.
              // Cards saved before are left out: someone else may have moved them since.
              onMoved({ ...Object.fromEntries(nodes.filter((n) => !stored[n.id]).map((n) => [n.id, n.position])), ...moved });
            }}
            onPointerCancel={() => cancel()}
            onLostPointerCapture={() => cancel()}
          >
            <span className="flex items-center gap-1.5 px-4 pt-3 text-xs font-medium text-muted-foreground">
              <ServerIcon className="size-3" /> {list[0].data.copy?.serverName || list[0].data.s.serverName || "Server"}
            </span>
          </div>
        );
      })}
    </ViewportPortal>
  );
}

function ServiceCardNode({ data, selected }: NodeProps<ServiceNode>) {
  const { s } = data;
  const issue = s.issues[0];
  return (
    <div
      style={{ width: CARD_W, height: heightOf(s) }}
      className={cn(
        "group flex cursor-pointer flex-col rounded-xl border bg-surface transition-[border-color,box-shadow] duration-150 hover:shadow-md",
        issue?.tone === "bad" ? "border-bad/50" : issue?.tone === "warn" ? "border-warn/50" : selected ? "border-primary" : "border-line hover:border-line-strong",
      )}
    >
      <Handle type="target" position={Position.Left} className="!size-2 !min-h-0 !min-w-0 !border-0 !bg-transparent" isConnectable={false} />
      <div className="flex items-start gap-3 px-3.5 pt-3">
        <ServiceIcon type={s.type} engine={s.engine} icon={s.icon} source={sourceKind(s)} size="sm" />
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="truncate text-sm font-medium text-fg">{s.name}</span>
          </span>
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="truncate text-xs text-muted-foreground">{s.domain ?? s.source ?? (s.engine ? s.engine : s.type)}</span>
            {s.spread && (
              <span
                title={`Also runs on ${s.alsoOn.map((o) => o.name).join(", ")}`}
                className="flex-none rounded-md bg-primary-soft px-1.5 py-px text-[10.5px] font-medium text-primary"
              >
                Main{s.spread.mainShare !== null ? ` · ${s.spread.mainShare}%` : ""}
              </span>
            )}
          </span>
        </div>
        {s.domain && (
          <a
            href={`${s.domainHttps ? "https" : "http"}://${s.domain}`}
            target="_blank"
            rel="noopener noreferrer"
            onClick={(e) => e.stopPropagation()}
            className="nodrag flex-none rounded-md p-1 text-faint transition-colors hover:bg-hover hover:text-primary"
            aria-label={`Open ${s.domain}`}
          >
            <ArrowUpRight className="size-3.5" />
          </a>
        )}
      </div>
      {/* With volumes, the strip under the status is the card's one divider. */}
      <div className={cn("mt-auto flex items-center justify-between gap-2 px-3.5 py-2", !s.volumes.length && "border-t border-line")}>
        <StatusLabel status={s.status} className="text-xs" />
        {s.lastDeploy?.status === "waiting" ? (
          <WaitingMark className="text-xs" />
        ) : (
          issue && (
            <span className={cn("flex min-w-0 items-center gap-1 text-xs", issue.tone === "bad" ? "text-bad" : "text-warn")} title={s.issues.map((i) => i.text).join("\n")}>
              <AlertTriangle className="size-3 flex-none" />
              <span className="truncate">{s.issues.length > 1 ? `${s.issues.length} issues` : "Needs attention"}</span>
            </span>
          )
        )}
      </div>
      {s.volumes.length > 0 && <VolumeStrip volumes={s.volumes} />}
      <Handle type="source" position={Position.Right} className="!size-2 !min-h-0 !min-w-0 !border-0 !bg-transparent" isConnectable={false} />
    </div>
  );
}

/** Where a service keeps its data: a line per volume (or host folder), the rest counted. */
function VolumeStrip({ volumes }: { volumes: ServiceCardData["volumes"] }) {
  const shown = volumes.length > VOLUME_LINES ? volumes.slice(0, VOLUME_LINES) : volumes;
  const line = { height: VOLUME_LINE_H };
  return (
    <div className="flex flex-col rounded-b-2xl border-t border-line bg-surface-2/50 px-3.5 py-1.5 text-xs text-muted-foreground">
      {shown.map((v) => (
        <span
          key={v.name}
          style={line}
          className="flex min-w-0 items-center gap-2"
          title={`${v.bind ? "Folder" : "Volume"} ${v.name}${v.mountPath ? `, mounted at ${v.mountPath}` : ""}`}
        >
          {v.bind ? <Folder className="size-3.5 flex-none text-faint" /> : <HardDrive className="size-3.5 flex-none text-faint" />}
          <span className="min-w-0 flex-1 truncate text-fg-2">{v.label}</span>
          {v.bytes !== null && <span className="flex-none text-faint tabular-nums">{formatBytes(v.bytes)}</span>}
        </span>
      ))}
      {volumes.length > shown.length && (
        <span style={line} className="flex items-center text-faint">
          +{volumes.length - shown.length} more
        </span>
      )}
    </div>
  );
}

function KeptCardNode({ data }: NodeProps<KeptNode>) {
  const { k, onStart, onDelete } = data;
  const folder = k.volume.startsWith("/");
  return (
    <div
      style={{ width: CARD_W, height: CARD_H }}
      className="flex cursor-default flex-col rounded-xl border border-dashed border-line-strong bg-surface/70"
      title={`On ${k.serverName || "its server"}`}
    >
      <div className="flex items-start gap-3 px-3.5 pt-3">
        <span className="flex size-8 flex-none items-center justify-center rounded-lg bg-surface-2 text-muted-foreground">
          <KeptIcon k={k} className="size-4" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-sm font-medium text-fg" title={k.volume}>
            {keptLabel(k)}
          </span>
          <span className="truncate text-xs text-muted-foreground">
            From {k.serviceName}
            {k.engine ? ` · ${k.engine} ${k.version ?? ""}` : ""}
          </span>
        </div>
        <KeptMenu k={k} actions={{ onStart, onDelete }} />
      </div>
      <div className="mt-auto flex items-center justify-between gap-2 border-t border-dashed border-line px-3.5 py-2 text-xs text-muted-foreground">
        <span className="truncate">{k.bytes !== null ? formatBytes(k.bytes) : folder ? "Host folder" : "Volume"}</span>
        <span className="flex-none">
          Kept <TimeAgo date={k.createdAt} />
        </span>
      </div>
    </div>
  );
}

/** A copy's state in the words and colors of a service status. */
const COPY_STATUS: Record<CardCopy["state"], { status: string; note: string | null }> = {
  traffic: { status: "running", note: null },
  running: { status: "running", note: null },
  standby: { status: "running", note: "Standby" },
  pending: { status: "deploying", note: null },
  address: { status: "running", note: "Joining the network" },
  deploy: { status: "idle", note: null },
  network: { status: "running", note: "No private network" },
  down: { status: "crashed", note: "Not answering" },
  failed: { status: "failed", note: null },
};

/** The same app on another of its servers, like its own card with a dashed edge: opens the app. */
function CopyCardNode({ data, selected }: NodeProps<ServiceNode>) {
  const { s, copy } = data;
  if (!copy) return null;
  const { status, note } = COPY_STATUS[copy.state];
  return (
    <div
      style={{ width: CARD_W, height: CARD_H }}
      className={cn(
        "group flex cursor-pointer flex-col rounded-xl border border-dashed bg-surface transition-[border-color,box-shadow] duration-150 hover:shadow-md",
        selected ? "border-primary" : "border-line-strong hover:border-fg/30",
      )}
    >
      <Handle type="target" position={Position.Left} className="!size-2 !min-h-0 !min-w-0 !border-0 !bg-transparent" isConnectable={false} />
      <div className="flex items-start gap-3 px-3.5 pt-3">
        <ServiceIcon type={s.type} engine={s.engine} icon={s.icon} source={sourceKind(s)} size="sm" />
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="flex min-w-0 items-center gap-1.5">
            <span className="truncate text-sm font-medium text-fg">{s.name}</span>
            <span className="flex-none rounded-md bg-surface-2 px-1.5 py-px text-[10.5px] font-medium text-muted-foreground">Copy</span>
          </span>
          <span className="truncate text-xs text-muted-foreground">Same app on {copy.serverName}</span>
        </div>
      </div>
      <div className="mt-auto flex items-center justify-between gap-2 border-t border-line px-3.5 py-2">
        <StatusLabel status={status} className="text-xs" />
        {note ? (
          <span className={cn("truncate text-xs", copy.state === "standby" || copy.state === "address" ? "text-muted-foreground" : "text-bad")}>{note}</span>
        ) : (
          copy.share !== null && <span className="text-xs text-muted-foreground tabular-nums">{copy.share}% of visitors</span>
        )}
      </div>
    </div>
  );
}

const nodeTypes: NodeTypes = { service: ServiceCardNode, copy: CopyCardNode, kept: KeptCardNode };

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

const edgeTypes: EdgeTypes = { uses: UseEdgeView };

/** What is pointed at: a card (a copy counts as its app) or one line. */
type Focus = { service: string } | { edge: string } | null;

function edgesOf(services: ServiceCardData[], allLabels: boolean, focus: Focus): UseEdge[] {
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

type Props = {
  projectId: string;
  environmentId: string;
  environmentName: string;
  services: ServiceCardData[];
  /** Data deleted services of this environment left behind. */
  kept: KeptData[];
  /** Kept data was deleted: load the canvas again. */
  onKeptChange: () => void;
  saved: Record<string, Pos>;
  canManage: boolean;
};

function Canvas({ projectId, environmentId, environmentName, services, kept, onKeptChange, saved, canManage }: Props) {
  const router = useRouter();
  const confirm = useConfirm();
  const flow = useReactFlow();
  const fs = useCanvasFullscreen(flow);
  // Laid out again only when services or their uses change, not on every status refresh.
  // Copies are placed on their own (see build): adding one never moves the other cards.
  const shapeKey = JSON.stringify(services.map((s) => ({ id: s.id, serverId: s.serverId, uses: s.uses.map((u) => ({ id: u.id })), h: heightOf(s) })));
  const auto = React.useMemo(() => autoLayout(JSON.parse(shapeKey)), [shapeKey]);
  // Where each service sits: dragged here, saved before, or placed automatically.
  // A refresh hands over an equal but new object: only a real change of the saved places counts.
  const savedKey = JSON.stringify(saved);
  const stored = React.useMemo(() => JSON.parse(savedKey) as Record<string, Pos>, [savedKey]);
  const place = React.useCallback((id: string, current?: Pos): Pos => current ?? stored[id] ?? auto[id] ?? { x: 0, y: 0 }, [stored, auto]);
  const build = React.useCallback(
    (prev: ServiceNode[]): ServiceNode[] => {
      // New data keeps what React Flow knows about a card (its place, size, selection).
      const cards = services.map((s): ServiceNode => {
        const old = prev.find((n) => n.id === s.id);
        return { ...old, id: s.id, type: "service", position: place(s.id, old?.position), data: { s, projectId }, draggable: canManage };
      });
      // A copy never placed: the free spot of its server's box nearest to the app's own card, so the
      // line between them stays short and never lands on another card.
      const taken = cards.map((n) => ({ serverId: n.data.s.serverId, h: heightOf(n.data.s), ...n.position }));
      const copies = services.flatMap((s) =>
        (s.spread?.copies ?? []).map((copy): ServiceNode => {
          const id = copyNodeId(s.id, copy.serverId);
          const was = prev.find((n) => n.id === id);
          const main = cards.find((n) => n.id === s.id)?.position;
          const position =
            was?.position ??
            stored[id] ??
            (main &&
              copySpot(
                taken.filter((t) => t.serverId === copy.serverId),
                taken.filter((t) => t.serverId !== copy.serverId),
                main,
              )) ??
            // Nothing else of this server here yet: its own box, right of everything, level with the app.
            (taken.length ? { x: Math.max(...taken.map((t) => t.x)) + CARD_W + FRAME_PAD * 2 + 48, y: main?.y ?? 0 } : place(id));
          taken.push({ serverId: copy.serverId, h: CARD_H, ...position });
          return { ...was, id, type: "copy", position, data: { s, projectId, copy }, draggable: canManage };
        }),
      );
      return [...cards, ...copies];
    },
    [services, place, stored, projectId, canManage],
  );
  const [nodes, setNodes, onNodesChange] = useNodesState<ServiceNode>(build([]));
  // New data (status, a service added or removed) keeps what is already on the canvas where it is.
  React.useEffect(() => {
    setNodes((prev) => build(prev));
  }, [build, setNodes]);
  // Variable names show on the lines of what is pointed at; all of them at once when chosen in this browser.
  const [allLabels, toggleLabels] = useCollapsed("serve.canvas.allLabels");
  const [focus, setFocus] = React.useState<Focus>(null);
  const edges = React.useMemo(() => edgesOf(services, allLabels, focus), [services, allLabels, focus]);
  // The services that stay bright: both ends of every line of what is pointed at. Null: all of them.
  const bright = React.useMemo(() => {
    const lit = edges.filter((e) => focus && ("edge" in focus ? e.id === focus.edge : e.source === focus.service || e.target === focus.service));
    // A service without lines has nothing to point out.
    return lit.length ? new Set(lit.flatMap((e) => [e.source, e.target])) : null;
  }, [edges, focus]);
  const pointAt = (id: string) => {
    const service = nodes.find((n) => n.id === id)?.data.s.id;
    setFocus(service && edges.some((e) => e.source === service || e.target === service) ? { service } : null);
  };

  const { actions: keptActions, dialog: keptDialog } = useKeptActions(projectId, environmentName, canManage, onKeptChange);
  // Kept data sits where it was dragged or saved; else once under the services as laid out (saved
  // or automatic places, not live ones), so moving a card never moves it.
  const [keptMoved, setKeptMoved] = React.useState<Record<string, Pos>>({});
  // Where each kept card was first put: it stays there while services move and save.
  const keptPlaced = React.useRef<Record<string, Pos>>({});
  const baseKey = JSON.stringify(services.map((s) => ({ ...(stored[s.id] ?? auto[s.id]), h: heightOf(s) })));
  const keptNodes = React.useMemo((): KeptNode[] => {
    const ids = kept.map((k) => `kept:${k.kind}:${k.id}`);
    const places = keptLayout(ids, JSON.parse(baseKey));
    // Sized up front: these are not in the nodes state that takes React Flow's measurements.
    return kept.map((k) => {
      const id = `kept:${k.kind}:${k.id}`;
      return {
        id,
        type: "kept",
        position: keptMoved[id] ?? stored[id] ?? (keptPlaced.current[id] ??= places[id]),
        width: CARD_W,
        height: CARD_H,
        data: { k, ...keptActions },
        draggable: canManage,
        selectable: false,
      };
    });
  }, [kept, baseKey, stored, keptMoved, keptActions, canManage]);
  const allNodes = React.useMemo(
    () =>
      [...nodes, ...keptNodes].map((n) => ({
        ...n,
        className: cn("transition-opacity", bright && !(n.type !== "kept" && bright.has((n as ServiceNode).data.s.id)) && "opacity-25"),
      })),
    [nodes, keptNodes, bright],
  );

  // Refreshed after saving, so the page cache (used by Back) knows the new places.
  const save = useAction((positions: Record<string, Pos>) => saveCanvasPositions(environmentId, positions));
  const reset = useAction(() => resetCanvasLayout(environmentId), {
    onSuccess: () => {
      setNodes(build([]).map((n) => ({ ...n, position: auto[n.id] ?? n.position })));
      setKeptMoved({});
      keptPlaced.current = {};
      requestAnimationFrame(() => void flow.fitView({ ...CANVAS_FIT, duration: 300 }));
    },
  });

  return (
    <div ref={fs.ref} className={cn("serve-canvas", fs.className)}>
      <ReactFlow<ServiceNode | KeptNode>
        nodes={allNodes}
        edges={edges}
        nodeTypes={nodeTypes}
        edgeTypes={edgeTypes}
        // Kept cards are not in the nodes state: their changes (sizes, selection) are not kept.
        onNodesChange={(changes) => {
          // Kept cards are not in the nodes state: only where they are dragged is kept.
          const keptPlaces = changes.filter((c) => c.type === "position" && c.id.startsWith("kept:") && c.position);
          if (keptPlaces.length) setKeptMoved((prev) => ({ ...prev, ...Object.fromEntries(keptPlaces.map((c) => [(c as { id: string }).id, (c as { position: Pos }).position])) }));
          onNodesChange(changes.filter((c) => !("id" in c) || !c.id.startsWith("kept:")) as NodeChange<ServiceNode>[]);
        }}
        onNodeClick={(_e, node) => {
          if (node.type === "kept") return;
          // A copy opens its app.
          router.push(`/projects/${projectId}/services/${(node as ServiceNode).data.s.id}`);
        }}
        onNodeDragStop={(_e, _node, dragged) => {
          if (!canManage) return;
          const moved = Object.fromEntries(dragged.map((n) => [n.id, n.position]));
          if (Object.keys(moved).length) void save.run(moved);
        }}
        onNodeMouseEnter={(_e, node) => pointAt(node.id)}
        onNodeMouseLeave={() => setFocus(null)}
        // A tap counts as pointing at a line; a tap beside it ends that.
        onEdgeMouseEnter={(_e, edge) => setFocus({ edge: edge.id })}
        onEdgeMouseLeave={() => setFocus(null)}
        onEdgeClick={(_e, edge) => setFocus({ edge: edge.id })}
        onPaneClick={() => setFocus(null)}
        // Tab to a card does the same as pointing at it.
        onFocus={(e) => {
          const id = e.target.matches(".react-flow__node:focus-visible") && e.target.getAttribute("data-id");
          if (id) pointAt(id);
        }}
        onBlur={() => setFocus(null)}
        nodesConnectable={false}
        edgesFocusable={false}
        elementsSelectable
        fitView
        fitViewOptions={CANVAS_FIT}
        minZoom={0.25}
        maxZoom={1.75}
        proOptions={{ hideAttribution: true }}
      >
        <Background variant={BackgroundVariant.Dots} gap={20} size={1.2} color="var(--input)" />
        <ServerFrames nodes={nodes} canManage={canManage} setNodes={setNodes} stored={stored} onMoved={(moved) => void save.run(moved)} />
      </ReactFlow>
      {/* On the left: the lower right corner holds the running deployments and problems. */}
      <div className="pointer-events-none absolute bottom-4 left-4 flex items-end gap-2 *:pointer-events-auto">
        <div className="flex items-center gap-1 rounded-xl border border-line bg-surface/95 p-1 backdrop-blur">
          <ToolButton label="Zoom out" onClick={() => void flow.zoomOut({ duration: 200 })}>
            <Minus />
          </ToolButton>
          <ToolButton label="Zoom in" onClick={() => void flow.zoomIn({ duration: 200 })}>
            <Plus />
          </ToolButton>
          <ToolButton label="Fit to screen" onClick={() => void flow.fitView({ ...CANVAS_FIT, duration: 300 })}>
            <Scan />
          </ToolButton>
          <ToolButton label={allLabels ? "Show variable names only when pointing" : "Always show variable names"} onClick={toggleLabels}>
            {allLabels ? <CaptionsOff /> : <Captions />}
          </ToolButton>
          <ToolButton label={fs.full ? "Exit full screen" : "Full screen"} onClick={fs.toggle}>
            {fs.full ? <Minimize2 /> : <Maximize2 />}
          </ToolButton>
          {canManage && (
            <ToolButton
              label="Arrange automatically"
              onClick={async () => {
                if (
                  await confirm({
                    title: "Arrange automatically?",
                    description: "Services go back to automatic places for everyone. Moved cards lose their places.",
                    confirmLabel: "Arrange",
                  })
                )
                  void reset.run();
              }}
            >
              <LayoutGrid />
            </ToolButton>
          )}
        </div>
        <Legend services={services} />
      </div>
      {keptDialog}
    </div>
  );
}

function ToolButton({ label, onClick, children }: { label: string; onClick: () => void; children: React.ReactNode }) {
  return (
    <Tooltip content={label}>
      <button
        type="button"
        aria-label={label}
        onClick={onClick}
        className="flex size-8 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-hover hover:text-fg [&_svg]:size-4"
      >
        {children}
      </button>
    </Tooltip>
  );
}

/** What the lines mean, only for the kinds on this canvas. */
function Legend({ services }: { services: ServiceCardData[] }) {
  const byId = new Map(services.map((s) => [s.id, s]));
  const uses = services.flatMap((s) => s.uses.map((u) => ({ u, across: s.serverId !== byId.get(u.id)?.serverId && u.private })));
  if (!uses.length) return null;
  const kinds = [
    { on: uses.some((x) => !x.across && !x.u.broken), color: "var(--input)", dash: false, text: "Uses (in the color of the service used)" },
    { on: uses.some((x) => x.across && !x.u.broken), color: "var(--primary)", dash: false, text: "Over the private network" },
    { on: uses.some((x) => x.u.broken), color: "var(--bad)", dash: true, text: "Not reachable: no shared network" },
  ].filter((k) => k.on);
  return (
    <div className="hidden flex-col gap-1.5 rounded-xl border border-line bg-surface/95 px-3 py-3 text-xs text-muted-foreground backdrop-blur xl:flex">
      {kinds.map((k) => (
        <span key={k.text} className="flex items-center gap-2">
          <svg width="22" height="6" aria-hidden>
            <line x1="0" y1="3" x2="22" y2="3" stroke={k.color} strokeWidth="1.5" strokeDasharray={k.dash ? "4 3" : undefined} />
          </svg>
          {k.text}
        </span>
      ))}
    </div>
  );
}

export function ProjectCanvas(props: Props) {
  return (
    <ReactFlowProvider>
      <Canvas {...props} />
    </ReactFlowProvider>
  );
}
