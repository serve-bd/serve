import type * as React from "react";
import { useOutletContext } from "react-router";
import type { AppShell } from "@/components/shell/app-shell";

export type ShellData = Omit<React.ComponentProps<typeof AppShell>, "children">;

/** What the frame loaded: the person, the open organization and what they may do. */
export const useShell = () => useOutletContext<ShellData>();
