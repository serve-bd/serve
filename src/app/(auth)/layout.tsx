import type { Metadata } from "next";
import { connection } from "next/server";
import { Logo } from "@/components/brand";
import { getBrand } from "@/server/branding";
import { DEFAULT_PRODUCT_NAME } from "@/lib/branding";
import { cn } from "@/lib/utils";

/** Sign-in pages: "<page> · <name>", the only titles that carry the name. */
export async function generateMetadata(): Promise<Metadata> {
  const { name } = await getBrand();
  return { title: { default: name, template: `%s · ${name}` } };
}

export default async function AuthLayout({ children }: LayoutProps<"/">) {
  await connection();
  const brand = await getBrand();
  // A custom name or logo makes the sign-in pages white labeled: their brand over the form, nothing about Serve.
  const custom = brand.name !== DEFAULT_PRODUCT_NAME || !!brand.logoUrl;
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center bg-bg px-4 py-10 sm:px-8">
      {/* With a custom brand the greeting is for screen readers only: the brand above says where you are. */}
      <div className={cn("flex w-full max-w-[360px] animate-rise flex-col", custom ? "gap-8 [&_[data-auth-greeting]]:sr-only" : "gap-5")}>
        {brand.logoUrl ? (
          <Logo className="gap-2.5 self-center" logoClassName="h-10" textClassName="text-lg" />
        ) : custom ? (
          // No logo of their own: their name alone, not Serve's mark.
          <span className="self-center font-display text-xl font-medium tracking-tight text-fg">{brand.name}</span>
        ) : (
          <Logo withText={false} className="self-center" markClassName="size-10" />
        )}
        {children}
      </div>
    </main>
  );
}
