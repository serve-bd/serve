import "@xyflow/react/dist/base.css";
import * as React from "react";
import { Background, BackgroundVariant, type NodeChange, ReactFlow, ReactFlowProvider, useNodesState, useReactFlow } from "@xyflow/react";
import { Captions, CaptionsOff, LayoutGrid, Maximize2, Minimize2, Minus, Plus, Scan } from "lucide-react";
import { useRouter } from "@/lib/navigation";
import { Tooltip } from "@/components/ui/tooltip";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { resetCanvasLayout, saveCanvasPositions } from "@/actions/projects";
import type { ServiceCardData, KeptData } from "@/lib/api-types";
import { cn } from "@/lib/utils";
import { CANVAS_FIT, useCanvasFullscreen } from "@/hooks/use-canvas-fullscreen";
import { autoLayout, CARD_H, CARD_W, FRAME_PAD, keptLayout, type Pos } from "@/lib/canvas-layout";
import { useKeptActions } from "./kept-data";
import { useCollapsed } from "@/screens/service/variables/replica-vars";
import { heightOf, type ServiceNode, copyNodeId, copySpot, type KeptNode, nodeTypes, ServerFrames } from "./canvas-nodes";
import { type Focus, edgesOf, edgeTypes } from "./canvas-lines";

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
