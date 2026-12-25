import * as React from "react";
import Link from "next/link";
import { ArrowLeft, ChevronRight } from "lucide-react";
import { cn } from "@/lib/utils";
import { MobileNavButton } from "./nav-context";

export type Crumb = { label: React.ReactNode; href?: string };

export function Breadcrumbs({ items }: { items: Crumb[] }) {
  return (
    <nav aria-label="Breadcrumb" className="flex min-w-0 items-center gap-1.5 text-sm text-muted-foreground">
      {items.map((c, i) => (
        <React.Fragment key={i}>
          {i > 0 && <ChevronRight className="size-3.5 shrink-0 text-faint" />}
          {c.href ? (
            <Link href={c.href} className="truncate transition-colors hover:text-fg">
              {c.label}
            </Link>
          ) : (
            <span className="truncate text-foreground">{c.label}</span>
          )}
        </React.Fragment>
      ))}
    </nav>
  );
}

/**
 * The bar across the top of the content: where you are on the left, page-wide controls on the
 * right. It stays put while the page scrolls; on phones it also opens the menu.
 */
export function TopBar({ items, actions }: { items: Crumb[]; actions?: React.ReactNode }) {
  return (
    <header className="sticky top-0 z-30 flex h-12 items-center gap-2 border-b bg-background px-4 sm:px-6">
      <MobileNavButton />
      <div className="min-w-0 flex-1">
        <Breadcrumbs items={items} />
      </div>
      {actions && <div className="flex flex-none items-center gap-2">{actions}</div>}
    </header>
  );
}

/** The top bar, then the title, description and actions as part of the page, aligned with PageBody. */
export function PageHeader({
  title,
  description,
  actions,
  breadcrumbs,
  crumb,
  crumbActions,
  stackActions,
  back,
  className,
  column,
  children,
}: {
  /** Omit for pages whose content starts right away; the breadcrumb then needs `crumb`. */
  title?: React.ReactNode;
  description?: React.ReactNode;
  actions?: React.ReactNode;
  breadcrumbs?: Crumb[];
  /** Breadcrumb label for top-level pages without `breadcrumbs` (defaults to the title). */
  crumb?: React.ReactNode;
  /** Controls at the right end of the breadcrumb bar (like an environment picker on phones). */
  crumbActions?: React.ReactNode;
  /** Phones: the actions get their own full-width row under the title, so a long title is not cut. */
  stackActions?: boolean;
  /** A link above the title back to the list this page belongs to. */
  back?: { href: string; label: string };
  className?: string;
  /** The width of the page's content column (PageBody's `className`, e.g. max-w-4xl), so the actions end where the content ends. */
  column?: string;
  children?: React.ReactNode;
}) {
  return (
    <>
      <TopBar items={breadcrumbs ?? [{ label: crumb ?? title }]} actions={crumbActions} />
      {(title || description || actions || children) && (
        <div className={cn("mx-auto w-full max-w-[1200px] px-4 pt-7 pb-2 sm:px-8", className)}>
          <div className={cn("flex flex-col gap-1", column)}>
            {back && (
              <Link href={back.href} className="-mt-2 mb-1.5 inline-flex w-fit items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-fg">
                <ArrowLeft className="size-3.5" /> {back.label}
              </Link>
            )}
            {/* Actions sit beside the title (under it on phones with stackActions); the description runs full width under both. */}
            <div className={cn("flex min-w-0 justify-between gap-3", stackActions ? "flex-col sm:flex-row sm:items-center" : "items-center")}>
              {title && <h1 className="min-w-0 truncate text-xl leading-tight font-semibold tracking-tight">{title}</h1>}
              {actions && (
                <div
                  className={cn("flex flex-wrap items-center gap-2", stackActions ? "w-full sm:ml-auto sm:w-auto sm:flex-none sm:justify-end" : "ml-auto flex-none justify-end")}
                >
                  {actions}
                </div>
              )}
            </div>
            {description && <p className="max-w-2xl text-sm text-muted-foreground">{description}</p>}
            {children}
          </div>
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
