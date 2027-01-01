import type * as React from "react";
import Link from "@/components/link";
import { ChevronRight } from "lucide-react";
import { cn } from "@/lib/utils";
import { MobileNavButton, SidebarToggle } from "./nav-context";

export type Crumb = { label: React.ReactNode; href?: string };

/** Where you are. The last step is the page itself: its heading. Phones have room for the last two steps only. */
function Breadcrumbs({ items, heading }: { items: Crumb[]; heading: boolean }) {
  return (
    <nav aria-label="Breadcrumb" className="flex min-w-0 items-center gap-1.5 text-sm text-muted-foreground">
      {items.map((c, i) => {
        const Label = heading && i === items.length - 1 ? "h1" : "span";
        return (
          <span key={i} className={cn("flex min-w-0 items-center gap-1.5", i < items.length - 2 && "max-sm:hidden")}>
            {i > 0 && <ChevronRight className={cn("size-3.5 shrink-0 text-faint", i === items.length - 2 && "max-sm:hidden")} />}
            {c.href ? (
              <Link href={c.href} className="truncate transition-colors hover:text-fg">
                {c.label}
              </Link>
            ) : (
              <Label className="min-w-0 truncate text-foreground">{c.label}</Label>
            )}
          </span>
        );
      })}
    </nav>
  );
}

/**
 * The bar across the top of the content: where you are on the left, the page's actions on the
 * right, in the same column as the page. It stays put while the page scrolls; on phones it also opens the menu, and the actions
 * go to a second row when they do not fit.
 */
export function TopBar({ items, actions, heading = true }: { items: Crumb[]; actions?: React.ReactNode /** Off when the page has a heading of its own. */; heading?: boolean }) {
  return (
    <header className="sticky top-0 z-30 border-b bg-background">
      <div className="mx-auto flex min-h-12 w-full max-w-[1200px] flex-wrap items-center gap-x-3 px-4 sm:flex-nowrap sm:px-8">
        <div className="flex h-11 min-w-0 flex-auto items-center gap-2">
          <MobileNavButton />
          <Breadcrumbs items={items} heading={heading} />
        </div>
        {actions && <div className="ml-auto flex flex-none items-center gap-2 max-sm:py-1.5">{actions}</div>}
      </div>
    </header>
  );
}

/** The top bar of a page that fills the window: the same path and actions, floating over the content. */
export function FloatingTopBar({ items, actions }: { items: Crumb[]; actions?: React.ReactNode }) {
  const pill = "pointer-events-auto flex min-h-11 min-w-0 max-w-full items-center gap-2 rounded-xl border border-line bg-surface/95 backdrop-blur";
  return (
    <header className="pointer-events-none absolute inset-x-2 top-2 z-30 sm:inset-x-4 sm:top-4 flex flex-wrap items-center justify-between gap-2">
      <div className={cn(pill, "px-3")}>
        <MobileNavButton />
        <SidebarToggle />
        <Breadcrumbs items={items} heading />
      </div>
      {actions && <div className={cn(pill, "ml-auto flex-wrap px-2 py-1.5")}>{actions}</div>}
    </header>
  );
}

/** The top bar with the page's name and actions, then a line about the page, aligned with PageBody. */
export function PageHeader({
  title,
  description,
  actions,
  breadcrumbs = [],
}: {
  /** The page's name, the last step of the path. Without it, `breadcrumbs` holds the whole path. */
  title?: React.ReactNode;
  /** Facts about this one thing, like a server's address. Not what the page is for: its content shows that. */
  description?: React.ReactNode;
  actions?: React.ReactNode;
  /** The steps above this page. */
  breadcrumbs?: Crumb[];
}) {
  return (
    <>
      <TopBar items={title ? [...breadcrumbs, { label: title }] : breadcrumbs} actions={actions} />
      {description && (
        <div className="mx-auto w-full max-w-[1200px] px-4 pt-5 sm:px-8">
          <p className="max-w-2xl text-sm text-muted-foreground">{description}</p>
        </div>
      )}
    </>
  );
}

/** Page content aligned with the header. `className` styles the inner column (e.g. max-w-3xl). */
export function PageBody({ className, children }: { className?: string; children: React.ReactNode }) {
  return (
    <div className="mx-auto w-full max-w-[1200px] px-4 pt-6 pb-16 sm:px-8">
      <div className={className}>{children}</div>
    </div>
  );
}
