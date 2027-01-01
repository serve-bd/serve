import Link from "@/components/link";
import { Activity } from "lucide-react";
import { Avatar, Card, EmptyState, TimeAgo } from "@/components/ui/misc";

export type ActivityRow = {
  id: string;
  message: string;
  userName: string | null;
  createdAt: string | Date;
  /** What the entry is about, when it still exists. */
  href: string | null;
};

export function ActivityRows({ items }: { items: ActivityRow[] }) {
  return (
    <Card className="overflow-hidden">
      {items.length === 0 ? (
        <EmptyState icon={<Activity />} title="No activity yet" />
      ) : (
        <ol className="divide-y divide-line">
          {items.map((a) => {
            const body = (
              <div className="flex items-center gap-3 px-5 py-3">
                <Avatar name={a.userName ?? "System"} />
                <div className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-sm text-fg-2">{a.message}</span>
                  <span className="text-xs text-faint">{a.userName ?? "System"}</span>
                </div>
                <TimeAgo date={a.createdAt} className="text-xs text-faint" />
              </div>
            );
            return (
              <li key={a.id}>
                {a.href ? (
                  <Link href={a.href} className="block transition-colors hover:bg-hover/40">
                    {body}
                  </Link>
                ) : (
                  body
                )}
              </li>
            );
          })}
        </ol>
      )}
    </Card>
  );
}
