import * as React from "react";
import { Handle, type Node, type NodeProps, type NodeTypes, Position, useReactFlow, ViewportPortal } from "@xyflow/react";
import { AlertTriangle, ArrowUpRight, Folder, HardDrive, Server as ServerIcon } from "lucide-react";
import { ServiceIcon } from "@/components/service-icon";
import { StatusLabel } from "@/components/ui/status";
import { WaitingMark } from "./waiting-mark";
import type { ServiceCardData, KeptData, CardCopy } from "@/lib/api-types";
import { cn, formatBytes } from "@/lib/utils";
import { CARD_H, CARD_W, cardHeight, FRAME_PAD, FRAME_TOP, type Pos, VOLUME_LINE_H, VOLUME_LINES } from "@/lib/canvas-layout";
import { TimeAgo } from "@/components/ui/misc";
import { KeptIcon, KeptMenu, keptLabel } from "./kept-data";

/** A service's card, or (copy) the same app on another of its servers. */
export type ServiceNode = Node<{ s: ServiceCardData; projectId: string; copy?: CardCopy }, "service" | "copy">;

export const copyNodeId = (serviceId: string, serverId: string) => `copy:${serviceId}:${serverId}`;

/** Data a deleted service left behind: placed automatically, never dragged or saved. */
export type KeptNode = Node<{ k: KeptData; onStart: ((k: KeptData) => void) | null; onDelete: ((k: KeptData) => void) | null }, "kept">;

export const heightOf = (s: ServiceCardData) => cardHeight(s.volumes.length);

/**
 * Where a new copy card goes in its server's box: beside a row (either end), or in a new row above
 * or under the box, whichever is nearest to the app's own card and clear of every card and of the
 * other servers' boxes. Null when its server has no card yet.
 */
export function copySpot(there: (Pos & { h: number })[], others: (Pos & { h: number })[], near: Pos): Pos | null {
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
export function ServerFrames({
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

export const nodeTypes: NodeTypes = { service: ServiceCardNode, copy: CopyCardNode, kept: KeptCardNode };
