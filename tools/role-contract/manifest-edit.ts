/** Set dependencies in the text of a `.zpkg.toml` and keep everything else as it is. */
import assert from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { isTable, parseToml } from "../../scripts/lib/toml.ts";
import type { TomlTable } from "../../scripts/lib/toml.ts";

const DEPENDENCIES_HEADER = /^\s*\[\s*dependencies\s*\]\s*(?:#.*)?$/;
const TABLE_HEADER = /^\s*\[.*\]\s*(?:#.*)?$/;
const ASSIGNMENT =
  /^(?<before>\s*(?<key>"(?:[^"\\]|\\.)*"|'[^']*'|[A-Za-z0-9_-]+)\s*=\s*)(?:"(?:[^"\\]|\\.)*"|'[^']*')(?<after>\s*(?:#.*)?)$/;

const parse = (text: string, name: string): TomlTable => {
  const result = parseToml(text);
  return result.ok ? result.table : assert.fail(`${name} is not valid TOML: ${result.error}`);
};

/** A quoted key may have escapes, so the TOML reader decodes it. */
const decodeKey = (key: string): string => Object.keys(parse(`${key} = 0`, "a dependency name"))[0] ?? key;

const assignment = ([name, version]: readonly [string, string]): string => `${JSON.stringify(name)} = ${JSON.stringify(version)}`;

const replaceVersion = (line: string, updates: ReadonlyMap<string, string>): readonly [string, string | null] => {
  const ending = /\r?\n$/.exec(line)?.[0] ?? "";
  const { before = "", key = "", after = "" } = ASSIGNMENT.exec(line.slice(0, line.length - ending.length))?.groups ?? {};
  const name = key === "" ? "" : decodeKey(key);
  const version = updates.get(name);
  return version === undefined ? [line, null] : [`${before}${JSON.stringify(version)}${after}${ending}`, name];
};

const isContent = (line: string): boolean => !/^\s*(?:#|$)/.test(line);

/** Every line keeps its own end. New lines get the end of the first line. */
const edit = (text: string, updates: ReadonlyMap<string, string>): string => {
  const newline = /\r?\n/.exec(text)?.[0] ?? "\n";
  const lines = text.split(/(?<=\n)/);
  const sorted = [...updates].toSorted(([left], [right]) => (left < right ? -1 : 1));
  const header = lines.findIndex((line) => DEPENDENCIES_HEADER.test(line.trimEnd()));
  const open = (part: string): string => (part === "" || part.endsWith("\n") ? part : `${part}${newline}`);
  if (header < 0) {
    const gap = text === "" || lines.at(-1)?.trim() === "" ? "" : newline;
    return [open(text), gap, "[dependencies]", newline, ...sorted.map((item) => `${assignment(item)}${newline}`)].join("");
  }
  const start = header + 1;
  const next = lines.findIndex((line, index) => index >= start && TABLE_HEADER.test(line.trimEnd()));
  const end = next < 0 ? lines.length : next;
  const replaced = lines.slice(start, end).map((line) => replaceVersion(line, updates));
  const found = new Set(replaced.map(([, name]) => name));
  const added = sorted.filter(([name]) => !found.has(name)).map((item) => `${assignment(item)}${newline}`);
  // New lines follow the last dependency, before the comments and empty lines of the next table.
  const last = start + replaced.findLastIndex(([line]) => isContent(line)) + 1;
  const result = [...lines.slice(0, start), ...replaced.map(([line]) => line), ...lines.slice(end)];
  const before = result.slice(0, last).join("");
  return [added.length > 0 ? open(before) : before, ...added, ...result.slice(last)].join("");
};

/** The new text. It fails unless the result differs from the old document in exactly these values. */
export const setDependencies = (text: string, updates: ReadonlyMap<string, string>): string => {
  const result = edit(text, updates);
  const before = parse(text, "the manifest");
  const dependencies = before.dependencies ?? {};
  assert.ok(isTable(dependencies), "[dependencies] must be a table");
  const expected = { ...before, dependencies: { ...dependencies, ...Object.fromEntries(updates) } };
  const same = isDeepStrictEqual(comparable(parse(result, "the changed manifest")), comparable(expected));
  assert.ok(same, "the manifest has a form that this tool cannot edit; change its dependencies by hand");
  return result;
};

/** Tables without a prototype and ordinary objects with the same content are equal. */
const comparable = (value: unknown): unknown => {
  if (Array.isArray(value)) return value.map(comparable);
  return isTable(value) ? new Map(Object.entries(value).map(([key, item]) => [key, comparable(item)])) : value;
};
