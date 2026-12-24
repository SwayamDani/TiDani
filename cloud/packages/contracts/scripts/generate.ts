// Generates src/generated/*.ts (zod schemas and their types) from the JSON
// Schema snapshots in shared/schema/, which pydantic writes
// (`python -m swarm_contracts.schema`).
//
//   pnpm generate                      rewrite the generated files
//   pnpm generate --check              exit 1 if any is out of date
//
// It understands exactly the JSON Schema pydantic emits for our models and
// throws on any keyword it doesn't, so a new construct fails the build
// instead of being silently dropped from validation.

import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type JsonSchema = { [key: string]: Json };

const HERE = dirname(fileURLToPath(import.meta.url));
export const SCHEMA_DIR = join(HERE, "..", "..", "..", "..", "shared", "schema");
export const OUT_DIR = join(HERE, "..", "src", "generated");

// Keywords that only document. Everything else must be handled below.
const ANNOTATIONS = new Set(["title", "description", "examples"]);

// `format` values that name a hand-written type in src/.
const FORMATS: Record<string, string> = { uuid: "uuid", "swarm-clearance": "clearance", "swarm-file-type": "fileType", "swarm-centroid": "centroid", "swarm-key-id": "keyId", "swarm-routing-key": "routingKey", "swarm-bloom-bits": "bloomBits" };

function isSchema(value: Json | undefined): value is JsonSchema {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function pascal(snake: string): string {
  return snake.replace(/(^|_)([a-z])/g, (_, __: string, c: string) => c.toUpperCase());
}

function literal(value: Json): string {
  return JSON.stringify(value);
}

function comment(text: string, indent = ""): string {
  const lines = text.trim().replace(/\*\//g, "*\\/").split("\n");
  return `${indent}/**\n${lines.map((l) => `${indent} *${l ? ` ${l}` : ""}`).join("\n")}\n${indent} */\n`;
}

function number(schema: JsonSchema, key: string): number | undefined {
  const value = schema[key];
  if (value === undefined) return undefined;
  if (typeof value !== "number") throw new Error(`${key} must be a number`);
  return value;
}

class Emitter {
  private readonly used = new Set<string>();

  constructor(private readonly where: string) {}

  helpers(): string[] {
    return [...this.used].sort();
  }

  /** A zod expression for `schema`. `seen` collects the keywords consumed, to catch the rest. */
  expr(schema: JsonSchema, path: string): string {
    const seen = new Set<string>(ANNOTATIONS);
    const take = (key: string): Json | undefined => {
      seen.add(key);
      return schema[key];
    };
    const out = this.base(schema, take, path);
    const unknown = Object.keys(schema).filter((k) => !seen.has(k));
    if (unknown.length > 0) {
      throw new Error(`${this.where} ${path}: unsupported JSON Schema keyword(s) ${unknown.join(", ")}`);
    }
    return out;
  }

  private base(schema: JsonSchema, take: (key: string) => Json | undefined, path: string): string {
    const ref = take("$ref");
    if (typeof ref === "string") {
      const name = /^#\/\$defs\/(\w+)$/.exec(ref)?.[1];
      if (name === undefined) throw new Error(`${this.where} ${path}: unsupported $ref ${ref}`);
      return `${name}Schema`;
    }

    const constant = take("const");
    if (constant !== undefined) {
      take("type");
      return `z.literal(${literal(constant)})`;
    }

    const choices = take("enum");
    if (Array.isArray(choices)) {
      take("type");
      if (!choices.every((c) => typeof c === "string")) throw new Error(`${this.where} ${path}: non-string enum`);
      return `z.enum(${literal(choices)})`;
    }

    const anyOf = take("anyOf");
    if (Array.isArray(anyOf)) {
      const members = anyOf.filter(isSchema);
      const rest = members.filter((m) => m["type"] !== "null");
      const nullable = rest.length < members.length;
      const [only] = rest;
      const inner =
        rest.length === 1 && only !== undefined
          ? this.expr(only, `${path}.anyOf`)
          : `z.union([${rest.map((m, i) => this.expr(m, `${path}.anyOf[${String(i)}]`)).join(", ")}])`;
      return nullable ? `${inner}.nullable()` : inner;
    }

    const oneOf = take("oneOf");
    if (Array.isArray(oneOf)) {
      const discriminator = take("discriminator");
      const property = isSchema(discriminator) ? discriminator["propertyName"] : undefined;
      if (typeof property !== "string") throw new Error(`${this.where} ${path}: oneOf without a discriminator`);
      // The mapping repeats what each member's `const` already says.
      const members = oneOf.filter(isSchema).map((m, i) => this.expr(m, `${path}.oneOf[${String(i)}]`));
      return `z.discriminatedUnion(${literal(property)}, [${members.join(", ")}])`;
    }

    const type = take("type");
    switch (type) {
      case "string": {
        const format = take("format");
        if (format !== undefined) {
          const helper = typeof format === "string" ? FORMATS[format] : undefined;
          if (helper === undefined) throw new Error(`${this.where} ${path}: unknown format ${JSON.stringify(format)}`);
          // The hand-written type is the whole rule; the pattern beside it is documentation.
          take("pattern");
          this.used.add(helper);
          return helper;
        }
        if (take("pattern") !== undefined) {
          // Python's `re` and JavaScript's RegExp differ; translate by hand when one appears.
          throw new Error(`${this.where} ${path}: pattern without a format`);
        }
        const min = number(schema, "minLength");
        const max = number(schema, "maxLength");
        take("minLength");
        take("maxLength");
        if (min === undefined && max === undefined) return "z.string()";
        this.used.add("text");
        const bounds = [min === undefined ? "" : `min: ${String(min)}`, max === undefined ? "" : `max: ${String(max)}`];
        return `text({ ${bounds.filter(Boolean).join(", ")} })`;
      }
      case "integer":
      case "number": {
        let out = type === "integer" ? "z.int()" : "z.number()";
        const bounds: [string, string][] = [
          ["minimum", "gte"],
          ["maximum", "lte"],
          ["exclusiveMinimum", "gt"],
          ["exclusiveMaximum", "lt"],
        ];
        for (const [key, method] of bounds) {
          const value = number(schema, key);
          take(key);
          if (value !== undefined) out += `.${method}(${String(value)})`;
        }
        return out;
      }
      case "boolean":
        return "z.boolean()";
      case "array": {
        const items = take("items");
        if (!isSchema(items)) throw new Error(`${this.where} ${path}: array without items`);
        let out = `z.array(${this.expr(items, `${path}.items`)})`;
        const min = number(schema, "minItems");
        const max = number(schema, "maxItems");
        take("minItems");
        take("maxItems");
        if (min !== undefined) out += `.min(${String(min)})`;
        if (max !== undefined) out += `.max(${String(max)})`;
        return out;
      }
      case "object":
        return this.object(schema, take, path);
      default:
        throw new Error(`${this.where} ${path}: unsupported type ${JSON.stringify(type ?? null)}`);
    }
  }

  private object(schema: JsonSchema, take: (key: string) => Json | undefined, path: string): string {
    const properties = take("properties");
    const additional = take("additionalProperties");
    const required = take("required");
    const refine = take("x-refine");

    if (isSchema(properties)) {
      // A model. pydantic writes `additionalProperties: false` for extra="forbid", which every one of ours is.
      if (additional !== false) throw new Error(`${this.where} ${path}: model without extra="forbid"`);
      const needed = new Set(Array.isArray(required) ? required : []);
      const fields = Object.entries(properties).map(([name, value]) => {
        if (!isSchema(value)) throw new Error(`${this.where} ${path}.${name}: not a schema`);
        const { default: fallback, ...rest } = value;
        let field = this.expr(rest, `${path}.${name}`);
        if (fallback !== undefined) {
          // zod shallow-clones it per parse; ours are flat, so no two parses share one. A
          // hand-written type's default is its input form, so it goes through the parse.
          const helper = Object.values(FORMATS).includes(field);
          field += `.${helper ? "prefault" : "default"}(${literal(fallback)})`;
        } else if (!needed.has(name)) {
          field += ".optional()";
        }
        const doc = typeof value["description"] === "string" ? comment(value["description"], "  ") : "";
        return `${doc}  ${/^\w+$/.test(name) ? name : literal(name)}: ${field},`;
      });
      const out = `z.strictObject({\n${fields.join("\n")}\n})`;
      if (refine === undefined) return out;
      if (typeof refine !== "string") throw new Error(`${this.where} ${path}: x-refine must name a check`);
      return `refine.${refine}(${out})`;
    }

    // A dict.
    if (refine !== undefined) throw new Error(`${this.where} ${path}: x-refine on a dict`);
    const names = take("propertyNames");
    const key = isSchema(names) ? this.expr({ type: "string", ...names }, `${path}.propertyNames`) : "z.string()";
    // pydantic writes a constrained key as one pattern holding the value schema. The key's
    // format (propertyNames) is its whole rule, as for a string: the pattern is documentation.
    const patterned = take("patternProperties");
    let value: Json | string | undefined = additional === true || additional === undefined ? "z.unknown()" : additional;
    if (patterned !== undefined) {
      const entries = isSchema(patterned) ? Object.values(patterned) : [];
      if (entries.length !== 1 || additional !== undefined || !isSchema(names)) {
        throw new Error(`${this.where} ${path}: patternProperties needs exactly one pattern and a key format`);
      }
      value = entries[0];
    }
    if (!isSchema(value) && value !== "z.unknown()") throw new Error(`${this.where} ${path}: bad additionalProperties`);
    let out = `z.record(${key}, ${typeof value === "string" ? value : this.expr(value, `${path}.values`)})`;
    const max = number(schema, "maxProperties");
    take("maxProperties");
    if (max !== undefined) {
      out += `.refine((o) => Object.keys(o).length <= ${String(max)}, { message: "at most ${String(max)} entries" })`;
    }
    return out;
  }
}

/** Names `$ref`ed anywhere inside `schema`. */
function refs(schema: Json, into = new Set<string>()): Set<string> {
  if (Array.isArray(schema)) {
    for (const item of schema) refs(item, into);
  } else if (isSchema(schema)) {
    for (const [key, value] of Object.entries(schema)) {
      if (key === "$ref" && typeof value === "string") into.add(value.replace("#/$defs/", ""));
      else refs(value, into);
    }
  }
  return into;
}

/** The TypeScript module for one snapshot file. */
export function render(file: string, snapshot: JsonSchema): string {
  const emitter = new Emitter(file);
  const defs = new Map<string, JsonSchema>();
  const sections: [string, JsonSchema][] = [];

  for (const [section, value] of Object.entries(snapshot)) {
    if (!isSchema(value)) throw new Error(`${file}: section ${section} is not a schema`);
    const { $defs, ...top } = value;
    for (const [name, def] of Object.entries(isSchema($defs) ? $defs : {})) {
      if (!isSchema(def)) throw new Error(`${file}: $defs.${name} is not a schema`);
      const known = defs.get(name);
      if (known !== undefined && JSON.stringify(known) !== JSON.stringify(def)) {
        throw new Error(`${file}: two different definitions of ${name}`);
      }
      defs.set(name, def);
    }
    // A section that is one model (it has a title) is also a definition under that title.
    const title = top["title"];
    if (typeof title === "string" && top["type"] === "object") {
      defs.set(title, top);
      if (pascal(section) !== title) sections.push([section, { $ref: `#/$defs/${title}` }]);
    } else {
      sections.push([section, top]);
    }
  }

  // Dependencies first.
  const order: string[] = [];
  const visit = (name: string, trail: string[]): void => {
    if (order.includes(name)) return;
    if (trail.includes(name)) throw new Error(`${file}: recursive definition ${[...trail, name].join(" → ")}`);
    const def = defs.get(name);
    if (def === undefined) throw new Error(`${file}: $ref to missing ${name}`);
    for (const dep of [...refs(def)].sort()) visit(dep, [...trail, name]);
    order.push(name);
  };
  for (const name of [...defs.keys()].sort()) visit(name, []);

  const body: string[] = [];
  for (const name of order) {
    const def = defs.get(name);
    if (def === undefined) continue;
    const doc = typeof def["description"] === "string" ? comment(def["description"]) : "";
    body.push(
      `${doc}export const ${name}Schema = ${emitter.expr(def, name)};\n` +
        `export type ${name} = z.output<typeof ${name}Schema>;\n`,
    );
  }
  for (const [section, top] of sections) {
    const name = pascal(section);
    body.push(
      `export const ${name}Schema = ${emitter.expr(top, section)};\n` +
        `export type ${name} = z.output<typeof ${name}Schema>;\n`,
    );
  }

  const helpers = emitter.helpers();
  const imports = ['import { z } from "zod";'];
  if (helpers.includes("clearance")) imports.push('import { clearance } from "../clearance.ts";');
  const runtime = helpers.filter((h) => h !== "clearance");
  if (runtime.length > 0) imports.push(`import { ${runtime.join(", ")} } from "../runtime.ts";`);
  if (body.some((b) => b.includes("refine."))) imports.push('import * as refine from "../refinements.ts";');

  return (
    `// Generated from shared/schema/${file} by scripts/generate.ts. Do not edit.\n\n` +
    `${imports.join("\n")}\n\n${body.join("\n")}`
  );
}

/** Every generated file, by its path, as it should be. */
export function generateAll(): Map<string, string> {
  const out = new Map<string, string>();
  const files = readdirSync(SCHEMA_DIR).filter((f) => f.endsWith(".json")).sort();
  for (const file of files) {
    const snapshot = JSON.parse(readFileSync(join(SCHEMA_DIR, file), "utf-8")) as Json;
    if (!isSchema(snapshot)) throw new Error(`${file}: not an object`);
    out.set(join(OUT_DIR, `${basename(file, ".json")}.ts`), render(file, snapshot));
  }
  // One namespace per snapshot: both protocols define RetrieveRequest, for one.
  const index = [...out.keys()]
    .map((p) => {
      const name = basename(p, ".ts").replace(/-([a-z0-9])/g, (_, c: string) => c.toUpperCase());
      return `export * as ${name} from "./${basename(p)}";\n`;
    })
    .join("");
  out.set(join(OUT_DIR, "index.ts"), `// Generated by scripts/generate.ts. Do not edit.\n\n${index}`);
  return out;
}

function main(): number {
  const check = process.argv.includes("--check");
  let stale = 0;
  for (const [path, text] of generateAll()) {
    let current = "";
    try {
      current = readFileSync(path, "utf-8");
    } catch {
      // Missing: stale.
    }
    if (current === text) continue;
    stale++;
    if (check) console.error(`out of date: ${path}`);
    else writeFileSync(path, text);
  }
  if (check && stale > 0) {
    console.error("run `pnpm --filter @swarm/contracts generate` and commit the result");
    return 1;
  }
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exitCode = main();
