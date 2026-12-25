import type { Metadata } from "next";
import { connection } from "next/server";
import { Logo } from "@/components/brand";
import { getBrand } from "@/server/branding";

export async function generateMetadata(): Promise<Metadata> {
  const { name } = await getBrand();
  return { title: { default: name, template: `%s · ${name}` } };
}

/** Connecting an app: one card in the middle, nothing beside it. */
export default async function OAuthLayout({ children }: LayoutProps<"/oauth">) {
  await connection();
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center bg-bg px-4 py-10">
      <Logo className="mb-7 gap-2.5" markClassName="size-7" logoClassName="h-8" textClassName="text-base" />
      <div className="w-full max-w-[460px] animate-rise">{children}</div>
    </main>
  );
}
