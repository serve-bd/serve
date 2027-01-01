import { useParams } from "react-router";
import { SettingsRedirect } from "@/app/(app)/projects/[projectId]/services/[serviceId]/settings/settings-redirect";

/** /settings opens General; old /settings#section links open that section. */
export default function Page() {
  const { projectId, serviceId } = useParams();
  return <SettingsRedirect base={`/projects/${projectId}/services/${serviceId}/settings`} />;
}
