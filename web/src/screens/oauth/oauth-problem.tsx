/** Why an app cannot connect. Shown here, never sent anywhere. */
export function OAuthProblem({ title, description }: { title: string; description: string }) {
  return (
    <div className="rounded-[18px] border border-line bg-surface p-6 text-center">
      <h1 className="font-display text-[19px] font-medium text-fg">{title}</h1>
      <p className="mt-2 text-sm leading-relaxed text-muted-foreground">{description}</p>
    </div>
  );
}
