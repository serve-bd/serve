import * as React from "react";
import Link from "@/components/link";
import { usePathname } from "@/lib/navigation";
import { ChevronLeft } from "lucide-react";
import { Skeleton } from "@/components/ui/misc";
import { prepareCode } from "@/lib/page/early";
import { cn } from "@/lib/utils";
import { NeedsAttention } from "./section-picker";

/**
 * The sidebar follows where you are: the main menu, then a project, a service, its settings. A
 * page area describes its menu with `useSidebarView`; the shell shows the deepest one that
 * covers the current path and slides between them.
 */
type SidebarItem = {
  href: string;
  label: string;
  icon?: React.ReactNode;
  active: boolean;
  count?: number;
  issue?: "bad" | "warn" | null;
  danger?: boolean;
  /** A menu button at the right end of the row; it shows on hover (always on touch screens and on the open page). */
  actions?: React.ReactNode;
  /** Pages below this one, listed under it while it is open. */
  sub?: { href: string; label: string; active: boolean }[];
};

type SidebarView = {
  /** Changes when the menu becomes another one: that is when it slides. */
  id: string;
  /** How deep it is: a larger number slides in from the right, a smaller one from the left. */
  depth: number;
  /** The paths it covers, with everything below them. */
  root: string | string[];
  back: { href: string; label: string };
  /** For screen readers only: the page shows the name already. */
  title: string;
  groups: { title?: string; items: SidebarItem[] }[];
  /** A link that stays at the bottom while the list scrolls. */
  footer?: { href: string; label: string; icon: React.ReactNode };
};

type Views = Record<string, SidebarView>;
const RegisterContext = React.createContext<React.Dispatch<React.SetStateAction<Views>>>(() => {});
const ViewsContext = React.createContext<Views>({});

export function SidebarViewProvider({ children }: { children: React.ReactNode }) {
  const [views, setViews] = React.useState<Views>({});
  return (
    <RegisterContext.Provider value={setViews}>
      <ViewsContext.Provider value={views}>{children}</ViewsContext.Provider>
    </RegisterContext.Provider>
  );
}

/** Shows this menu in the sidebar while the calling component is on the page. */
export function useSidebarView(view: SidebarView) {
  const key = React.useId();
  const register = React.useContext(RegisterContext);
  // Every render: the menu holds live data (status, warnings). Only the sidebar renders again for it.
  React.useLayoutEffect(() => register((v) => ({ ...v, [key]: view })));
  React.useLayoutEffect(
    () => () =>
      register((v) => {
        const { [key]: _gone, ...rest } = v;
        return rest;
      }),
    [key, register],
  );
}

const covers = (root: string | string[], pathname: string) => [root].flat().some((r) => pathname === r || pathname.startsWith(`${r}/`));
/** Paths whose own menu arrives with the page. */
const HAS_VIEW = /^\/(projects\/(?!new(\/|$))[^/]+|servers\/(?!new(\/|$))[^/]+|settings|agent)(\/|$)/;

type Shown = SidebarView | "main" | "loading";
const idOf = (s: Shown) => (typeof s === "string" ? s : s.id);
const depthOf = (s: Shown) => (typeof s === "string" ? 0 : s.depth);

function useShownView(): Shown {
  const pathname = usePathname();
  const views = React.useContext(ViewsContext);
  const match = Object.values(views)
    .filter((v) => covers(v.root, pathname))
    .sort((a, b) => b.depth - a.depth)[0];
  const waiting = !match && HAS_VIEW.test(pathname);
  // No menu came (a page that does not exist): the main one, so there is always a way out.
  const [gaveUp, setGaveUp] = React.useState<string | null>(null);
  React.useEffect(() => {
    if (!waiting) return;
    const t = setTimeout(() => setGaveUp(pathname), 3000);
    return () => clearTimeout(t);
  }, [waiting, pathname]);
  // While the next page loads, the menu that is there stays.
  const [last, setLast] = React.useState<Shown>(waiting ? "loading" : (match ?? "main"));
  const shown: Shown = match ?? (waiting && gaveUp !== pathname ? last : "main");
  if (shown !== last) setLast(shown);
  return shown;
}

const scrollerClass = "scrollbar-thin min-h-0 flex-1 overflow-y-auto px-3 pt-2 pb-4";

/** The sidebar's menu area. `main` is the main menu. */
export function SidebarNav({ main, onNavigate }: { main: React.ReactNode; onNavigate?: () => void }) {
  const shown = useShownView();
  const [step, setStep] = React.useState<{ now: Shown; leaving: Shown | null; dir: "in" | "out" | "same" }>({ now: shown, leaving: null, dir: "same" });
  if (idOf(shown) !== idOf(step.now)) {
    const from = depthOf(step.now);
    const to = depthOf(shown);
    setStep({ now: shown, leaving: step.now === "loading" ? null : step.now, dir: to > from ? "in" : to < from ? "out" : "same" });
  } else if (shown !== step.now) setStep({ ...step, now: shown });

  // Each menu keeps its scroll position for when you come back to it.
  const scroll = React.useRef<Record<string, number>>({});
  const panel = React.useRef<HTMLElement>(null);
  // A link followed with the keyboard: its menu goes away, so the new one takes the focus.
  const byKeyboard = React.useRef(false);
  const id = idOf(step.now);
  React.useLayoutEffect(() => {
    const list = panel.current?.querySelector("[data-scroll]");
    if (list) list.scrollTop = scroll.current[id] ?? 0;
    if (byKeyboard.current) panel.current?.focus({ preventScroll: true });
    byKeyboard.current = false;
  }, [id]);

  const content = (s: Shown) =>
    s === "main" ? (
      <div data-scroll className={scrollerClass}>
        {main}
      </div>
    ) : s === "loading" ? (
      <MenuSkeleton />
    ) : (
      <ViewMenu view={s} onNavigate={onNavigate} />
    );
  const panelClass = "absolute inset-0 flex flex-col bg-sidebar outline-none";
  const moving = step.leaving !== null;
  return (
    <div className="relative min-h-0 flex-1 overflow-hidden">
      {step.leaving && (
        <div
          key={`${idOf(step.leaving)}:leaving`}
          inert
          className={cn(panelClass, step.dir === "in" ? "animate-nav-leave-left" : step.dir === "out" ? "z-10 animate-nav-leave-right" : "animate-nav-fade-out")}
        >
          {content(step.leaving)}
        </div>
      )}
      <nav
        key={id}
        ref={panel}
        tabIndex={-1}
        aria-label={typeof step.now === "string" ? "Main" : step.now.title}
        onScrollCapture={(e) => {
          scroll.current[id] = (e.target as HTMLElement).scrollTop;
        }}
        onClickCapture={(e) => {
          byKeyboard.current = e.detail === 0;
        }}
        onAnimationEnd={(e) => e.target === e.currentTarget && setStep((s) => ({ ...s, leaving: null }))}
        className={cn(panelClass, moving && (step.dir === "in" ? "z-10 animate-nav-enter-right" : step.dir === "out" ? "animate-nav-enter-left" : "z-10 animate-nav-fade-in"))}
      >
        {content(step.now)}
      </nav>
    </div>
  );
}

function MenuSkeleton() {
  return (
    <div className="flex flex-col gap-4 px-5 pt-5" aria-hidden>
      {["w-20", "w-32", "w-24", "w-28", "w-20", "w-32"].map((w, i) => (
        <Skeleton key={i} className={cn("h-3.5", w)} />
      ))}
    </div>
  );
}

const rowClass = "flex h-8 items-center gap-2 rounded-md px-2 text-sm transition-colors";

function ViewMenu({ view, onNavigate }: { view: SidebarView; onNavigate?: () => void }) {
  const pages = view.groups.flatMap((g) => g.items.map((i) => i.href)).join("\n");
  React.useEffect(() => pages.split("\n").forEach(prepareCode), [pages]);
  return (
    <>
      {/* The way back, not an entry of the menu: smaller, and only as wide as its text. */}
      <div className="flex-none px-3 pt-3">
        <Link
          href={view.back.href}
          onClick={onNavigate}
          className="group flex h-6 w-fit max-w-full items-center gap-1 rounded-md pr-2 pl-1 text-xs text-muted-foreground transition-colors hover:bg-foreground/5 hover:text-fg pointer-coarse:h-8"
        >
          <ChevronLeft className="size-3.5 shrink-0 transition-transform group-hover:-translate-x-0.5" />
          <span className="truncate">{view.back.label}</span>
        </Link>
      </div>
      <div data-scroll className={scrollerClass}>
        {view.groups.map((g, gi) => (
          <div key={g.title ?? gi} className="flex flex-col gap-0.5 not-first:pt-3">
            {g.title && <div className="flex h-7 items-center px-2 text-xs font-medium text-muted-foreground">{g.title}</div>}
            {g.items.map((item) => (
              <div key={item.href} className="group/row relative flex flex-col gap-0.5">
                <Link
                  href={item.href}
                  onClick={onNavigate}
                  aria-current={item.active ? "page" : undefined}
                  className={cn(
                    rowClass,
                    item.danger
                      ? item.active
                        ? "bg-bad/10 font-medium text-bad"
                        : "text-bad/80 hover:bg-bad/10 hover:text-bad"
                      : item.active
                        ? "bg-foreground/[0.07] font-medium"
                        : "text-fg-2 hover:bg-foreground/5 [&>svg]:text-muted-foreground",
                    "[&>svg]:size-4 [&>svg]:shrink-0",
                    item.actions && "pr-9",
                  )}
                >
                  {item.icon}
                  <span className="min-w-0 flex-1 truncate">{item.label}</span>
                  {!!item.count && <span className="rounded-full bg-foreground/[0.08] px-1.5 text-xs leading-5 font-medium tabular-nums">{item.count}</span>}
                  {item.issue && <NeedsAttention tone={item.issue} />}
                </Link>
                {item.actions && (
                  <div
                    className={cn(
                      "absolute top-0.5 right-0.5 transition-opacity focus-within:opacity-100 group-hover/row:opacity-100 has-[[data-popup-open]]:opacity-100 pointer-coarse:opacity-100",
                      !item.active && "opacity-0",
                    )}
                  >
                    {item.actions}
                  </div>
                )}
                {item.active && !!item.sub?.length && (
                  <div className="mb-1 ml-4 flex animate-fade-in flex-col gap-0.5 border-l pl-2">
                    {item.sub.map((s) => (
                      <Link
                        key={s.href}
                        href={s.href}
                        onClick={onNavigate}
                        aria-current={s.active ? "page" : undefined}
                        className={cn(rowClass, "h-7", s.active ? "font-medium text-fg" : "text-muted-foreground hover:bg-foreground/5 hover:text-fg")}
                      >
                        <span className="truncate">{s.label}</span>
                      </Link>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </div>
        ))}
      </div>
      {view.footer && (
        <div className="flex-none px-3 py-2">
          <Link
            href={view.footer.href}
            onClick={onNavigate}
            className={cn(rowClass, "text-fg-2 hover:bg-foreground/5 [&>svg]:size-4 [&>svg]:shrink-0 [&>svg]:text-muted-foreground")}
          >
            {view.footer.icon}
            <span className="truncate">{view.footer.label}</span>
          </Link>
        </div>
      )}
    </>
  );
}
