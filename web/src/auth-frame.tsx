import type * as React from "react";
import { Logo, useBrand } from "@/components/brand";
import { DEFAULT_PRODUCT_NAME } from "@/lib/branding";
import { cn } from "@/lib/utils";

/** The frame of the sign-in pages: src/app/(auth)/layout.tsx. */
export function AuthFrame({ children }: { children: React.ReactNode }) {
  const brand = useBrand();
  const custom = brand.name !== DEFAULT_PRODUCT_NAME || !!brand.logoUrl;
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center bg-bg px-4 py-10 sm:px-8">
      {/* With a custom brand the greeting is for screen readers only: the brand above says where you are. */}
      <div className={cn("flex w-full max-w-[360px] animate-rise flex-col", custom ? "gap-8 [&_[data-auth-greeting]]:sr-only" : "gap-5")}>
        {brand.logoUrl ? (
          <Logo className="gap-2.5 self-center" logoClassName="h-10" textClassName="text-lg" />
        ) : custom ? (
          <span className="self-center font-display text-xl font-medium tracking-tight text-fg">{brand.name}</span>
        ) : (
          <Logo withText={false} className="self-center" markClassName="size-10" />
        )}
        {children}
      </div>
    </main>
  );
}
