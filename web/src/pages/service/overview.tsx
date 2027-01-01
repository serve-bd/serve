import useSWR from "swr";
import { DatabaseOverview } from "@/screens/service/database-overview";
import { ImageUpdatesCard } from "@/screens/service/image-updates-card";
import { ServiceOverview } from "@/screens/service/overview";
import { PageBody } from "@/components/shell/page-header";
import { load } from "@/lib/page/load";
import { databaseProps, type OverviewAnswer, overviewProps } from "@/pages/service/props";
import { useService, useServiceApi } from "@/frames/service";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const { frame } = useService();
  const page = usePage<OverviewAnswer>(useServiceApi("overview"), frame.service.name);
  const isDatabase = page.data && "database" in page.data;
  // Offered for the public port's allow list.
  const { data: visitor } = useSWR<{ ip: string | null }>(isDatabase ? "/api/app/visitor" : null, load, { revalidateOnFocus: false });
  if (!page.data) return page.state;
  if (!("database" in page.data))
    return (
      <PageBody>
        <ServiceOverview {...overviewProps(page.data)} />
      </PageBody>
    );
  return (
    <PageBody className="flex flex-col gap-6">
      <ImageUpdatesCard serviceId={frame.service.id} base={`/projects/${frame.project.id}/services/${frame.service.id}`} check={page.data.imageCheck} isDatabase />
      <DatabaseOverview {...databaseProps(page.data)} viewerIp={visitor?.ip ?? null} />
    </PageBody>
  );
}
