import Link from "@/components/link";
import { Layers3 } from "lucide-react";
import { ServiceIcon } from "@/components/service-icon";
import { Badge, Card, CardHeader, EmptyState, TimeAgo } from "@/components/ui/misc";
import { StatusLabel } from "@/components/ui/status";

export type ServerService = {
  id: string;
  name: string;
  type: string;
  status: string;
  icon: string | null;
  engine: string | null;
  sourceType: string | null;
  serverId: string;
  updatedAt: string;
  projectId: string;
  projectName: string;
  environmentName: string;
};

/** The organization's services on a server; `hidden` counts the others, which are never named. */
export function ServerServices({ serverId, serverName, services: visible, hidden }: { serverId: string; serverName: string; services: ServerService[]; hidden: number }) {
  const running = visible.filter((s) => s.status === "running").length;
  return (
    <Card>
      <CardHeader
        title="Services"
        description={
          visible.length
            ? `${running} of ${visible.length} running on ${serverName}.${hidden ? ` ${hidden} more belong to other organizations or projects you cannot see.` : ""}`
            : `Nothing of yours runs on ${serverName} yet.${hidden ? ` ${hidden} services belong to other organizations or projects you cannot see.` : ""}`
        }
      />
      {visible.length ? (
        <div className="divide-y divide-line">
          {visible.map((s) => (
            <Link key={s.id} href={`/projects/${s.projectId}/services/${s.id}`} className="flex items-center gap-3 px-5 py-3 transition-colors hover:bg-hover/60">
              <ServiceIcon
                type={s.type}
                engine={s.engine}
                icon={s.icon}
                source={s.sourceType === "git" || s.sourceType === "image" || s.sourceType === "dockerfile" || s.sourceType === "upload" ? s.sourceType : null}
                size="sm"
              />
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="flex min-w-0 items-center gap-2">
                  <span className="truncate text-sm font-medium text-fg">{s.name}</span>
                  {s.serverId !== serverId && <Badge>Extra replicas</Badge>}
                </span>
                <span className="truncate text-xs text-muted-foreground">
                  {s.projectName} · {s.environmentName}
                </span>
              </span>
              <StatusLabel status={s.status} className="w-28 flex-none text-xs" />
              <span className="hidden w-20 flex-none text-right text-xs text-faint @md/page:block">
                <TimeAgo date={s.updatedAt} />
              </span>
            </Link>
          ))}
        </div>
      ) : (
        <EmptyState icon={<Layers3 />} title="No services here" description="Pick this server under Deploy to when you add a service." />
      )}
    </Card>
  );
}
