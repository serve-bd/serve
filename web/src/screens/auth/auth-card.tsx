import { cn } from "@/lib/utils";

/** Sign-in form block: title, optional subtitle, then the form. No card; the page is the surface. */
export function AuthCard({
  title,
  description,
  eyebrow,
  children,
  className,
  greeting,
}: {
  title: React.ReactNode;
  description?: React.ReactNode;
  eyebrow?: React.ReactNode;
  children?: React.ReactNode;
  className?: string;
  /** A plain welcome (the sign-in page): white-labeled pages keep it for screen readers only. */
  greeting?: boolean;
}) {
  return (
    <section className={cn("w-full", className)}>
      <header data-auth-greeting={greeting || undefined} className="mb-6 flex flex-col gap-1.5 text-center">
        {eyebrow && <p className="text-xs font-medium text-faint">{eyebrow}</p>}
        <h1 className="font-display text-xl font-medium tracking-tight text-fg">{title}</h1>
        {description && <p className="text-sm leading-relaxed text-muted-foreground">{description}</p>}
      </header>
      {children}
    </section>
  );
}

/** Inline form error shown above the submit button. */
export function AuthError({ children }: { children: React.ReactNode }) {
  if (!children) return null;
  return (
    <p role="alert" className="rounded-lg border border-bad/20 bg-bad-soft px-3 py-2 text-sm text-bad">
      {children}
    </p>
  );
}
