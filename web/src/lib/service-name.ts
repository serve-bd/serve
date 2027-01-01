/** What an input keeps while the user types. */
export function typedServiceName(value: string) {
  return value.replace(/[^A-Za-z0-9-]/g, "").slice(0, 60);
}
