"use client";

import * as React from "react";
import { Menu as MenuIcon, PanelLeft } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Tooltip } from "@/components/ui/tooltip";

/** The sidebar's width, as in AppShell's classes. */
export const SIDEBAR_W = 248;

/** `open`: the navigation drawer on phones and tablets. `sidebar`: whether the sidebar shows on wide windows. */
export const NavContext = React.createContext<{ open: () => void; sidebar: boolean; setSidebar: (shown: boolean) => void }>({
  open: () => {},
  sidebar: true,
  setSidebar: () => {},
});

/** Hides the sidebar for more room, on pages that fill the window. It comes back when the page is left. */
export function SidebarToggle() {
  const { sidebar, setSidebar } = React.useContext(NavContext);
  React.useEffect(() => () => setSidebar(true), [setSidebar]);
  const label = sidebar ? "Hide sidebar" : "Show sidebar";
  return (
    <Tooltip content={label}>
      <Button variant="ghost" size="icon" onClick={() => setSidebar(!sidebar)} aria-label={label} className="-ml-1.5 max-lg:hidden">
        <PanelLeft />
      </Button>
    </Tooltip>
  );
}

export function MobileNavButton() {
  const { open } = React.useContext(NavContext);
  return (
    <Button variant="ghost" size="icon" onClick={open} aria-label="Open navigation" className="-ml-1.5 lg:hidden">
      <MenuIcon />
    </Button>
  );
}
