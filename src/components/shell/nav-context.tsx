"use client";

import * as React from "react";
import { Menu as MenuIcon } from "lucide-react";
import { Button } from "@/components/ui/button";

/** Opens the navigation drawer on phones and tablets; the page's top bar holds the button. */
export const NavContext = React.createContext<{ open: () => void }>({ open: () => {} });

export function MobileNavButton() {
  const { open } = React.useContext(NavContext);
  return (
    <Button variant="ghost" size="icon" onClick={open} aria-label="Open navigation" className="-ml-1.5 lg:hidden">
      <MenuIcon />
    </Button>
  );
}
