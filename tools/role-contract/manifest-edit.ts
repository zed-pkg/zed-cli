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
  const { before = "", key = "", after = "" } = ASSIGNMENT.exec(line)?.groups ?? {};
  const name = key === "" ? "" : decodeKey(key);
  const version = updates.get(name);
  return version === undefined ? [line, null] : [`${before}${JSON.stringify(version)}${after}`, name];
};

const edit = (lines: readonly string[], updates: ReadonlyMap<string, string>): readonly string[] => {
  const header = lines.findIndex((line) => DEPENDENCIES_HEADER.test(line));
  const sorted = [...updates].toSorted(([left], [right]) => (left < right ? -1 : 1));
  if (header < 0) {
    const content = lines.at(-1) === "" ? lines.slice(0, -1) : lines;
    const gap = content.length === 0 || content.at(-1)?.trim() === "" ? [] : [""];
    return [...content, ...gap, "[dependencies]", ...sorted.map(assignment), ""];
  }
  const start = header + 1;
  const next = lines.findIndex((line, index) => index >= start && TABLE_HEADER.test(line));
  const end = next < 0 ? lines.length : next;
  const replaced = lines.slice(start, end).map((line) => replaceVersion(line, updates));
  const found = new Set(replaced.map(([, name]) => name));
  const added = sorted.filter(([name]) => !found.has(name)).map(assignment);
  // New lines follow the last one of the table, before the empty lines that end it.
  const body = replaced.map(([line]) => line);
  const last = body.findLastIndex((line) => line.trim() !== "") + 1;
  const rest = body.slice(last);
  const ending = rest.length === 0 && end === lines.length && added.length > 0 ? [""] : rest;
  return [...lines.slice(0, start), ...body.slice(0, last), ...added, ...ending, ...lines.slice(end)];
};

/** The new text. It fails unless the result differs from the old document in exactly these values. */
export const setDependencies = (text: string, updates: ReadonlyMap<string, string>): string => {
  const newline = text.includes("\r\n") ? "\r\n" : "\n";
  const result = edit(text.split(/\r?\n/), updates).join(newline);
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
