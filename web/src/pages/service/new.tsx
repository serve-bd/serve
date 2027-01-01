import { useParams } from "react-router";
import { NewServiceWizard } from "@/screens/project/new/wizard";
import { type NewServiceData, newServiceProps } from "@/pages/service/new-props";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const { projectId = "" } = useParams();
  const search = useSearchParams();
  const page = usePage<NewServiceData>(`/api/app/projects/${encodeURIComponent(projectId)}/new-service?env=${encodeURIComponent(search.get("env") ?? "")}`, "New service");
  return page.data ? <NewServiceWizard {...newServiceProps(page.data, search)} /> : page.state;
}
