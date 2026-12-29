import { eq } from "drizzle-orm";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { newWidget, type WidgetType } from "@/lib/dashboard";
import { type OrgContext, requireOrg } from "@/server/auth";
import { widgetData } from "@/server/dashboard-widgets";
import { db, schema } from "@/server/db";
import { projectSummaries } from "@/server/queries";
import { pageProject } from "@/server/services/access";
import { renderMore } from "../../_components/widgets-more";

/** The member and the project of one of its pages; not found when they cannot open it. */
export async function projectOf(params: Promise<{ projectId: string }>) {
  const { projectId } = await params;
  const ctx = await requireOrg();
  return { ctx, project: await pageProject(projectId, ctx.org.id) };
}

/** A page about the whole project, all its environments. */
export function ProjectPageShell({ project, title, children }: { project: { id: string; name: string }; title: string; children: React.ReactNode }) {
  return (
    <>
      <PageHeader
        title={title}
        breadcrumbs={[
          { label: "Projects", href: "/projects" },
          { label: project.name, href: `/projects/${project.id}` },
        ]}
      />
      <PageBody className="@container/page">{children}</PageBody>
    </>
  );
}

/** Overview widgets filled with this project only, whole lists. `title`: for a page of one, whose name the page has already. */
export async function projectWidgets<T extends WidgetType>(ctx: OrgContext, projectId: string, types: T[], title?: string) {
  const [projects, environments] = await Promise.all([
    projectSummaries(ctx.org.id, [projectId]),
    db
      .select({ serviceId: schema.service.id, name: schema.environment.name })
      .from(schema.service)
      .innerJoin(schema.environment, eq(schema.service.environmentId, schema.environment.id))
      .where(eq(schema.service.projectId, projectId)),
  ]);
  const envOf = new Map(environments.map((e) => [e.serviceId, e.name]));
  // The same service in two environments has the same name: then each says where it is.
  const many = new Set(envOf.values()).size > 1;
  const named = projects.map((p) => ({ ...p, services: p.services.map((s) => (many ? { ...s, name: `${s.name} (${envOf.get(s.id)})` } : s)) }));
  const widgets = types.map((type) => ({ ...newWidget(type), id: type, title }));
  const data = await widgetData(ctx, { version: 2, rows: [{ id: "page", columns: [{ id: "page", width: 1, items: widgets }] }] }, named);
  return Object.fromEntries(widgets.map((w) => [w.type, renderMore(w, data, Number.POSITIVE_INFINITY)])) as Record<T, React.ReactNode>;
}
