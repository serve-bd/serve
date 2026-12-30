import YAML from "yaml";
import { ownerOf, replaceImage } from "@/lib/image-versions";

/** Only passes requests on: its version is not the version of the app behind it. */
const PROXY = /(^|\/)(nginx|nginx-unprivileged|caddy|traefik|haproxy|envoy|httpd)$/;

function split(ref: string) {
  const colon = ref.lastIndexOf(":");
  return colon > ref.lastIndexOf("/") ? { image: ref.slice(0, colon), tag: ref.slice(colon + 1) } : { image: ref, tag: "latest" };
}

export type MainImage = { image: string; tag: string /** Every reference that must have the same version, the main one first. */; refs: string[] };

/**
 * The image that is the app itself: the one of the service with the domain, or the only one.
 * Images of the same owner with the same tag are parts of the app (server and worker).
 */
export function mainImage(compose: string, service: string | null): MainImage | null {
  let services: Record<string, { image?: unknown } | null>;
  try {
    services = YAML.parse(compose)?.services ?? {};
  } catch {
    return null;
  }
  const refs = [...new Set(Object.values(services).flatMap((s) => (typeof s?.image === "string" ? [s.image] : [])))];
  const main = service ? services[service]?.image : refs.length === 1 ? refs[0] : null;
  if (typeof main !== "string" || main.includes("$") || main.includes("@")) return null;
  const { image, tag } = split(main);
  if (refs.length > 1 && PROXY.test(image)) return null;
  const parts = refs.filter((r) => r !== main && split(r).tag === tag && ownerOf(split(r).image) === ownerOf(image));
  return { image, tag, refs: [main, ...parts] };
}

/** The compose file with the app, and every part of it, on another version. */
export function withVersion(compose: string, main: MainImage, tag: string) {
  return main.refs.reduce((text, ref) => replaceImage(text, ref, `${split(ref).image}:${tag}`), compose);
}
