import * as React from "react";
import { Outlet } from "react-router";
import useSWR from "swr";
import { PageHeader } from "@/components/shell/page-header";
import { SectionNav } from "@/components/shell/section-nav";
import { load } from "@/lib/page/load";
import { useShell } from "@/frames/shell-data";
import { useRouter } from "@/lib/navigation";
import { Loading } from "@/lib/page/states";

/** The frame of the settings. */
export default function SettingsLayout() {
  const shell = useShell();
  const router = useRouter();
  const allowed = shell.isInstanceAdmin;
  const { data: warn } = useSWR<{ jobs: boolean; security: boolean }>(allowed ? "/api/app/settings/warnings" : null, load);
  React.useEffect(() => {
    if (!allowed) router.replace("/");
  }, [allowed, router]);
  if (!allowed) return null;
  return (
    <>
      <PageHeader title="Settings" />
      <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 px-4 pt-4 pb-16 sm:px-8 lg:flex-row lg:gap-10 lg:pt-6">
        <SectionNav
          title="Settings"
          root="/settings"
          back={{ href: "/", label: "Main menu" }}
          groups={[
            {
              items: [
                { href: "/settings", label: "General", icon: "Settings2", exact: true },
                { href: "/settings/branding", label: "Branding", icon: "Palette" },
                { href: "/settings/organizations", label: "Organizations", icon: "Building2" },
                { href: "/settings/users", label: "Users", icon: "Users" },
                { href: "/settings/email", label: "Email", icon: "Mail" },
                { href: "/settings/sign-in", label: "Sign-in", icon: "KeyRound" },
                { href: "/settings/advanced", label: "Advanced", icon: "SlidersHorizontal" },
                { href: "/settings/backups", label: "Backups", icon: "HardDriveDownload" },
                { href: "/settings/updates", label: "Updates", icon: "Download" },
                { href: "/settings/jobs", label: "Jobs", icon: "CalendarClock", warn: warn?.jobs },
                { href: "/settings/security", label: "Security", icon: "ShieldCheck", warn: warn?.security },
              ],
            },
          ]}
        />
        {/* Sections size their columns by this area, not the window: the menu beside it takes room. */}
        <div className="@container/page flex min-w-0 flex-1 flex-col gap-6">
          <React.Suspense fallback={<Loading />}>
            <Outlet context={shell} />
          </React.Suspense>
        </div>
      </div>
    </>
  );
}
