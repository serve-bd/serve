import { FileManager } from "@/components/files/file-manager";
import { NoAccess } from "@/components/no-access";
import { PageBody } from "@/components/shell/page-header";
import { filesProps, useService } from "@/frames/service";
import { useTitle } from "@/lib/page/title";

export default function Page() {
  useTitle("Files");
  const { shell, frame } = useService();
  if (!shell.access.permissions.includes("console.access")) return <NoAccess permission="console.access" />;
  return (
    <PageBody>
      <FileManager {...filesProps(frame)} />
    </PageBody>
  );
}
