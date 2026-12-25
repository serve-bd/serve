"use client";

import * as React from "react";
import type { ReactFlowInstance } from "@xyflow/react";
import { NavContext, SIDEBAR_W } from "@/components/shell/nav-context";
import { useFullscreen } from "@/hooks/use-fullscreen";

/** Fits the drawing between the floating bars above and below. */
export const CANVAS_FIT = { padding: { top: "88px", bottom: "76px", x: "24px" }, maxZoom: 1 } as const;

/** Canvas full screen: the canvas covers the whole window, and the drawing fits the new size. Also keeps the drawing centered when the sidebar hides. */
export function useCanvasFullscreen(flow: Pick<ReactFlowInstance, "fitView" | "getViewport" | "setViewport">) {
  const ref = React.useRef<HTMLDivElement>(null);
  const { full, toggle } = useFullscreen();

  // The canvas changed size: fit the drawing to it again (not on first paint, the canvas does that).
  const was = React.useRef(full);
  React.useEffect(() => {
    if (was.current === full) return;
    was.current = full;
    const id = requestAnimationFrame(() => void flow.fitView({ ...CANVAS_FIT, duration: 250 }));
    return () => cancelAnimationFrame(id);
  }, [full, flow]);

  // The sidebar went or came back: what was in the middle stays in the middle.
  const { sidebar } = React.useContext(NavContext);
  const hadSidebar = React.useRef(sidebar);
  React.useEffect(() => {
    if (hadSidebar.current === sidebar) return;
    hadSidebar.current = sidebar;
    const v = flow.getViewport();
    void flow.setViewport({ ...v, x: v.x + (sidebar ? -SIDEBAR_W : SIDEBAR_W) / 2 }, { duration: 300 });
  }, [sidebar, flow]);

  return { ref, full, toggle, className: full ? "fixed inset-0 z-40 bg-sunken" : "relative size-full" };
}
