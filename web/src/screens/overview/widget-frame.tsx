import Link from "@/components/link";
import { ArrowRight } from "lucide-react";
import { buttonVariants } from "@/components/ui/button";
import { Card, CardBody, CardHeader } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { type Widget, widgetTitle } from "@/lib/dashboard";

/**
 * A widget's frame: a card with a title bar, or no card and a small title on the page.
 * `flush` content (lists) runs edge to edge in a card.
 */
export function Frame({
  widget,
  title,
  action,
  flush,
  bare,
  children,
}: {
  widget: Widget;
  title?: string;
  action?: React.ReactNode;
  flush?: boolean;
  bare?: boolean;
  children: React.ReactNode;
}) {
  const heading = title ?? widgetTitle(widget);
  if (widget.frame === "plain") {
    return (
      <section data-frame="plain" className={cn("group/frame flex min-w-0 flex-col gap-2", widget.fill && "h-full")}>
        {!bare && (
          <h2 className="flex min-h-7 items-center justify-between gap-2 text-sm font-medium text-muted-foreground">
            <span className="truncate">{heading}</span>
            {action}
          </h2>
        )}
        <div className={cn("min-w-0", flush && "divide-y divide-line", widget.fill && "flex-1")}>{children}</div>
      </section>
    );
  }
  return (
    <Card data-frame="card" className={cn("group/frame flex min-w-0 flex-col", widget.fill && "h-full")}>
      {!bare && <CardHeader className="flex-nowrap items-center" title={<span className="truncate">{heading}</span>} actions={action} />}
      {flush ? <div className={cn("divide-y divide-line", widget.fill && "flex-1")}>{children}</div> : <CardBody className={cn(widget.fill && "flex-1")}>{children}</CardBody>}
    </Card>
  );
}

export function ViewAll({ href, more }: { href: string; more: number }) {
  return (
    <Link href={href} className={cn(buttonVariants({ variant: "ghost", size: "xs" }), "flex-none")}>
      {more > 0 ? `${more} more` : "View all"} <ArrowRight />
    </Link>
  );
}

export function Hint({ children }: { children: React.ReactNode }) {
  return <p className="py-2 text-sm text-muted-foreground">{children}</p>;
}
