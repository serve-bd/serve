/**
 * What the dashboard thinks each answer of the server looks like, read from its own TypeScript: the type of every
 * usePage<T>(address), useData<T>(address), useSWR<T>(address), load<T>(address) and callAction<T>(name). src/server/tests/whole.mts holds it
 * next to what the server really answers, so a field that one side renamed is found.
 */
import path from "node:path";
import ts from "typescript";

const SRC = path.resolve(import.meta.dirname, "../src");

const configFile = path.resolve(SRC, "../tsconfig.json");
const config = ts.parseJsonConfigFileContent(ts.readConfigFile(configFile, ts.sys.readFile).config, ts.sys, path.dirname(configFile));
const program = ts.createProgram(config.fileNames, config.options);
const checker = program.getTypeChecker();

/* Addresses */

/** A part of an address that is only known when the page runs. */
const ANY = "\0";
type Env = Map<ts.Symbol, string>;
const symbolOf = (node: ts.Node) => {
  const s = checker.getSymbolAtLocation(node);
  return s && s.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(s) : s;
};

/** The function or value behind a name: `const a = …`, `function a()`, `{ a: … }`. */
function behind(node: ts.Expression): ts.Node | undefined {
  if (ts.isPropertyAccessExpression(node)) {
    const object = result(node.expression);
    const prop = object && ts.isObjectLiteralExpression(object) ? object.properties.find((p) => p.name?.getText() === node.name.text) : undefined;
    return prop && ts.isPropertyAssignment(prop) ? prop.initializer : prop;
  }
  const d = symbolOf(node)?.valueDeclaration;
  return d && ts.isVariableDeclaration(d) ? d.initializer : d;
}

/** What a function gives back. */
function returned(fn: ts.Node | undefined): ts.Expression | undefined {
  if (!fn || !(ts.isArrowFunction(fn) || ts.isFunctionDeclaration(fn) || ts.isMethodDeclaration(fn)) || !fn.body) return;
  const body = fn.body;
  const out = ts.isBlock(body) ? body.statements.find(ts.isReturnStatement)?.expression : body;
  return out && ts.isParenthesizedExpression(out) ? out.expression : out;
}

/** An expression, with names and calls followed until something is written there. */
function result(node: ts.Expression): ts.Expression | undefined {
  if (ts.isCallExpression(node)) {
    const out = returned(behind(node.expression));
    return out && result(out);
  }
  if (ts.isIdentifier(node)) {
    const v = behind(node);
    return v && ts.isExpression(v) ? result(v) : undefined;
  }
  return node;
}

function addresses(node: ts.Node | undefined, env: Env = new Map()): string[] {
  if (!node) return [];
  if (ts.isStringLiteralLike(node)) return [node.text];
  if (ts.isParenthesizedExpression(node)) return addresses(node.expression, env);
  if (ts.isConditionalExpression(node)) {
    const both = [addresses(node.whenTrue, env), addresses(node.whenFalse, env)];
    return both.some((b) => b.length) ? both.flatMap((b) => (b.length ? b : [ANY])) : [];
  }
  if (ts.isBinaryExpression(node)) return addresses(node.right, env);
  if (ts.isTemplateExpression(node)) {
    let all = [node.head.text];
    for (const span of node.templateSpans) {
      const found = addresses(span.expression, env);
      all = all.flatMap((a) => (found.length ? found : [ANY]).map((f) => a + f + span.literal.text));
    }
    return all;
  }
  if (ts.isIdentifier(node)) {
    const known = env.get(symbolOf(node) as ts.Symbol);
    if (known !== undefined) return [known];
    const v = behind(node);
    return v && ts.isExpression(v) && !ts.isCallExpression(v) ? addresses(v, env) : v && ts.isCallExpression(v) ? addresses(v, env) : [];
  }
  if (ts.isCallExpression(node)) {
    const fn = behind(node.expression);
    const out = returned(fn);
    if (!out || !fn) return [];
    const inner: Env = new Map();
    for (const [i, p] of ((fn as ts.ArrowFunction).parameters ?? []).entries())
      inner.set(checker.getSymbolAtLocation(p.name) as ts.Symbol, addresses(node.arguments[i], env)[0] ?? ANY);
    return addresses(out, inner);
  }
  return [];
}

/* Types */

export type Shape =
  | { is: "any" | "string" | "number" | "boolean" | "null" }
  | { is: "value"; value: string | number | boolean }
  | { is: "list"; of: Shape }
  | { is: "one of"; of: Shape[] }
  | { is: "object"; has: Record<string, { shape: () => Shape; optional: boolean }>; rest?: () => Shape };

const made = new Map<ts.Type, Shape>();
/** Drawn by the page itself, never sent. */
const isOfReact = (t: ts.Type) => /^(ReactNode|ReactElement|Element|RefObject|ReactPortal)$/.test(t.aliasSymbol?.name ?? t.symbol?.name ?? "");

function shape(t: ts.Type): Shape {
  const known = made.get(t);
  if (known) return known;
  const s = make(t);
  made.set(t, s);
  return s;
}

function make(t: ts.Type): Shape {
  const has = (f: ts.TypeFlags) => (t.flags & f) !== 0;
  if (has(ts.TypeFlags.Any | ts.TypeFlags.Unknown | ts.TypeFlags.TypeParameter) || isOfReact(t) || t.getCallSignatures().length) return { is: "any" };
  if (t.isStringLiteral() || t.isNumberLiteral()) return { is: "value", value: t.value };
  if (has(ts.TypeFlags.BooleanLiteral)) return { is: "value", value: checker.typeToString(t) === "true" };
  if (has(ts.TypeFlags.StringLike)) return { is: "string" };
  if (has(ts.TypeFlags.NumberLike)) return { is: "number" };
  if (has(ts.TypeFlags.Boolean)) return { is: "boolean" };
  if (has(ts.TypeFlags.Null | ts.TypeFlags.Undefined | ts.TypeFlags.Void)) return { is: "null" };
  if (t.isUnion()) return { is: "one of", of: t.types.map(shape) };
  if (t.symbol?.name === "Date") return { is: "string" };
  if (checker.isTupleType(t)) return { is: "list", of: { is: "any" } };
  if (checker.isArrayType(t)) return { is: "list", of: shape(checker.getTypeArguments(t as ts.TypeReference)[0]) };
  const props = checker.getPropertiesOfType(t).map((p) => {
    const type = checker.getTypeOfSymbol(p);
    // undefined is left out of JSON.
    const optional =
      (p.flags & ts.SymbolFlags.Optional) !== 0 ||
      (type.isUnion() && type.types.some((u) => u.flags & ts.TypeFlags.Undefined)) ||
      type.getCallSignatures().length > 0 ||
      isOfReact(type);
    return [p.name, { shape: () => shape(type), optional }] as const;
  });
  const rest = checker.getIndexTypeOfType(t, ts.IndexKind.String);
  return { is: "object", has: Object.fromEntries(props), ...(rest ? { rest: () => shape(rest) } : {}) };
}

const say = (v: unknown) => (v === undefined ? "nothing" : JSON.stringify(v).slice(0, 60));

/** What is wrong with an answer: each place, with what was expected there. */
export function problems(s: Shape, v: unknown, at = ""): string[] {
  switch (s.is) {
    case "any":
      return [];
    case "null":
      return v === null || v === undefined ? [] : [`${at || "the answer"} is ${say(v)}, and has to be empty`];
    case "value":
      return v === s.value ? [] : [`${at} is ${say(v)}, and has to be ${say(s.value)}`];
    case "list":
      return Array.isArray(v) ? v.flatMap((x) => problems(s.of, x, `${at}[]`)) : [`${at || "the answer"} is ${say(v)}, and has to be a list`];
    case "one of": {
      const all = s.of.map((o) => problems(o, v, at));
      if (all.some((p) => !p.length)) return [];
      if (s.of.every((o) => o.is === "value" || o.is === "null"))
        return [`${at} is ${say(v)}, and has to be one of ${s.of.map((o) => (o.is === "value" ? say(o.value) : "null")).join(", ")}`];
      // The one that is meant is the one that fits best.
      return all.filter((_, i) => (s.of[i].is === "object") === (typeof v === "object" && v !== null && !Array.isArray(v))).sort((a, b) => a.length - b.length)[0] ?? all[0];
    }
    case "object":
      if (typeof v !== "object" || v === null || Array.isArray(v)) return [`${at || "the answer"} is ${say(v)}, and has to be an object`];
      return [
        ...Object.entries(s.has).flatMap(([k, p]) => {
          const x = (v as Record<string, unknown>)[k];
          return x === undefined
            ? p.optional
              ? []
              : [`${at}.${k} is missing`]
            : x === null && p.optional && problems(p.shape(), null).length
              ? [`${at}.${k} is null, and may only be left out`]
              : problems(p.shape(), x, `${at}.${k}`);
        }),
        ...(s.rest ? Object.entries(v).flatMap(([k, x]) => (k in s.has ? [] : problems((s.rest as () => Shape)(), x, `${at}.*`))) : []),
      ];
    default:
      return typeof v === s.is ? [] : [`${at || "the answer"} is ${say(v)}, and has to be a ${s.is}`];
  }
}

/* Calls */

/** The type of `data` in an action's answer that went well. */
function dataOf(t: ts.Type): ts.Type | undefined {
  for (const one of t.isUnion() ? t.types : [t]) {
    const data = checker.getPropertyOfType(one, "data");
    if (data) return checker.getTypeOfSymbol(data);
  }
}

/** `asks`: the words in the query of each call, since an address may answer differently with one. */
export type Page = { address: string; fits: (path: string) => boolean; shapes: { asks: string; shape: Shape }[] };
export const pages: Page[] = [];
export const actions = new Map<string, Shape>();
/** Addresses this script could not read. */
export const unread: string[] = [];

/** The addresses each file gives usePage or useData, with * for an open part. By its path in src. */
export const pageData = new Map<string, string[]>();

const words = (address: string) => [...new URLSearchParams(address.split("?")[1]?.replaceAll(ANY, ""))].map(([k]) => k).join();

const byAddress = new Map<string, Page>();
for (const file of program.getSourceFiles().filter((f) => f.fileName.startsWith(SRC))) {
  const visit = (node: ts.Node) => {
    ts.forEachChild(node, visit);
    if (!ts.isCallExpression(node) || !node.typeArguments?.length || !ts.isIdentifier(node.expression)) return;
    const name = node.expression.text;
    const type = checker.getTypeFromTypeNode(node.typeArguments[0]);
    if (name === "callAction") {
      const data = dataOf(type);
      if (data && ts.isStringLiteral(node.arguments[0])) actions.set(node.arguments[0].text, shape(data));
      return;
    }
    if (!["usePage", "useData", "useSWR", "load"].includes(name)) return;
    const found = addresses(node.arguments[0]).filter((a) => a.startsWith("/api/"));
    if (!found.length) unread.push(`${path.relative(SRC, file.fileName)}: ${node.arguments[0].getText().slice(0, 80)}`);
    const own = path.relative(SRC, file.fileName);
    if (name !== "useSWR" && name !== "load") pageData.set(own, [...(pageData.get(own) ?? []), ...found.map((a) => a.replaceAll(ANY, "*"))]);
    for (const a of found) {
      const address = a.split("?")[0].replaceAll(ANY, "*");
      let page = byAddress.get(address);
      if (!page) {
        const match = new RegExp(
          `^${address
            .split("*")
            .map((x) => x.replace(/[.+^${}()|[\]\\]/g, "\\$&"))
            .join("[^/?]+")}(\\?|$)`,
        );
        page = { address, fits: (p) => match.test(p), shapes: [] };
        byAddress.set(address, page);
        pages.push(page);
      }
      page.shapes.push({ asks: words(a), shape: shape(type) });
    }
  };
  visit(file);
}

/** The call an address belongs to: of those that fit, the one with the fewest open parts. */
export const pageOf = (path: string) => pages.filter((p) => p.fits(path)).sort((a, b) => a.address.split("*").length - b.address.split("*").length)[0];

/** What does not fit in an answer to GET `path`. Undefined: no page asks for it. */
export function check(path: string, answer: unknown): string[] | undefined {
  const page = pageOf(path);
  if (!page) return;
  const same = page.shapes.filter((s) => s.asks === words(path));
  return (same.length ? same : page.shapes).flatMap((s) => problems(s.shape, answer));
}

if (import.meta.main) {
  console.log(`${pages.length} addresses, ${actions.size} actions`);
  for (const p of pages.map((p) => p.address).sort()) console.log(p);
  if (unread.length) console.log(`\nNot read:\n${unread.join("\n")}`);
}
