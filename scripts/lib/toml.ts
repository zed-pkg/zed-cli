/**
 * A strict TOML 1.0 reader.
 *
 * Node has no TOML parser, and these checks must run on a plain checkout without installing
 * packages. Invalid documents are refused, never repaired: the callers are fail-closed gates.
 */
import assert from "node:assert/strict";

/** A date, a time or both, kept as written. */
export class TomlDateTime {
  readonly text: string;
  constructor(text: string) {
    this.text = text;
  }
}

export type TomlValue =
  | string
  | number
  | bigint
  | boolean
  | TomlDateTime
  | readonly TomlValue[]
  | TomlTable;

/** Tables have no prototype, so keys such as `constructor` are ordinary keys. */
export type TomlTable = { [key: string]: TomlValue };

export type TomlResult =
  | Readonly<{ ok: true; table: TomlTable }>
  | Readonly<{ ok: false; error: string }>;

export const isTable = (value: unknown): value is TomlTable =>
  typeof value === "object" && value !== null && !Array.isArray(value) && !(value instanceof TomlDateTime);

/** How a table came to be, which decides whether later lines may still extend it. */
type Origin = "implicit" | "header" | "dotted" | "inline";

const TOKENS = {
  blank: /[ \t]*/y,
  blankLines: /(?:[ \t\n]|#[^\x00-\x08\x0a-\x1f\x7f]*(?=\n|$))*/y,
  comment: /#[^\x00-\x08\x0a-\x1f\x7f]*/y,
  bareKey: /[A-Za-z0-9_-]+/y,
  basic: /"((?:[^"\\\x00-\x08\x0a-\x1f\x7f]|\\[^\n])*)"/y,
  literal: /'([^'\x00-\x08\x0a-\x1f\x7f]*)'/y,
  multilineBasic: /"""\n?((?:[^"\\\x00-\x08\x0b-\x1f\x7f]|\\[^]|"{1,2}(?!"))*"{0,2})"""/y,
  multilineLiteral: /'''\n?((?:[^'\x00-\x08\x0b-\x1f\x7f]|'{1,2}(?!'))*'{0,2})'''/y,
  boolean: /true|false/y,
  dateTime:
    /(\d{4})-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])(?:[Tt ](?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:[Zz]|[+-](?:[01]\d|2[0-3]):[0-5]\d)?)?/y,
  time: /(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?/y,
  special: /([+-]?)(inf|nan)/y,
  radix: /0(?:x[0-9A-Fa-f](?:_?[0-9A-Fa-f])*|o[0-7](?:_?[0-7])*|b[01](?:_?[01])*)/y,
  decimal: /[+-]?(?:0|[1-9](?:_?\d)*)((?:\.\d(?:_?\d)*)?(?:[eE][+-]?\d(?:_?\d)*)?)/y,
} as const;

const ESCAPE = /\\(?:([btnfr"\\])|u([0-9A-Fa-f]{4})|U([0-9A-Fa-f]{8})|([ \t]*\n[ \t\n]*)|[^]?)/g;
const SIMPLE_ESCAPES: Readonly<Record<string, string>> = {
  b: "\b",
  t: "\t",
  n: "\n",
  f: "\f",
  r: "\r",
  '"': '"',
  "\\": "\\",
};

const daysInMonth = (year: number, month: number): number => {
  const leap = (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
  return [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1] ?? 0;
};

const integer = (digits: string): number | bigint => {
  const negative = digits.startsWith("-");
  const magnitude = BigInt(digits.replace(/^[+-]/, ""));
  const value = negative ? -magnitude : magnitude;
  const small = Number(value);
  return Number.isSafeInteger(small) ? small : value;
};

/** The document, how far it has been read, and what each table read so far allows. */
type Reader = {
  readonly text: string;
  readonly origins: WeakMap<TomlTable, Origin>;
  readonly tableArrays: WeakMap<object, TomlTable[]>;
  at: number;
};

const fail = (reader: Reader, message: string, at = reader.at): never => {
  const before = reader.text.slice(0, at);
  const line = before.split("\n").length;
  const column = at - before.lastIndexOf("\n");
  return assert.fail(at >= reader.text.length ? `${message} (at end of document)` : `${message} (at line ${line}, column ${column})`);
};

const take = (reader: Reader, token: RegExp): RegExpExecArray | null => {
  token.lastIndex = reader.at;
  const match = token.exec(reader.text);
  reader.at += match?.[0].length ?? 0;
  return match;
};

const takeText = (reader: Reader, expected: string): boolean => {
  const found = reader.text.startsWith(expected, reader.at);
  reader.at += found ? expected.length : 0;
  return found;
};

const newTable = (reader: Reader, origin: Origin): TomlTable => {
  const table: TomlTable = Object.create(null);
  reader.origins.set(table, origin);
  return table;
};

const unescape = (reader: Reader, raw: string, start: number): string =>
  raw.replace(ESCAPE, (_all, simple?: string, short?: string, long?: string, continuation?: string) => {
    if (simple !== undefined) return SIMPLE_ESCAPES[simple] ?? "";
    if (continuation !== undefined) return "";
    const digits = short ?? long;
    if (digits === undefined) return fail(reader, "Unescaped '\\' in a string", start);
    const code = Number.parseInt(digits, 16);
    const scalar = code <= 0x10ffff && !(code >= 0xd800 && code <= 0xdfff);
    return scalar ? String.fromCodePoint(code) : fail(reader, "Escaped character is not a Unicode scalar value", start);
  });

const parseString = (reader: Reader): string | null => {
  const start = reader.at;
  if (reader.text.startsWith('"""', start)) {
    const match = take(reader, TOKENS.multilineBasic);
    return match ? unescape(reader, match[1] ?? "", start) : fail(reader, "Unterminated string");
  }
  if (reader.text.startsWith("'''", start)) return take(reader, TOKENS.multilineLiteral)?.[1] ?? fail(reader, "Unterminated string");
  return parseLineString(reader);
};

const parseLineString = (reader: Reader): string | null => {
  const start = reader.at;
  if (reader.text.startsWith('"', start)) {
    const match = take(reader, TOKENS.basic);
    return match ? unescape(reader, match[1] ?? "", start) : fail(reader, "Unterminated string");
  }
  if (reader.text.startsWith("'", start)) return take(reader, TOKENS.literal)?.[1] ?? fail(reader, "Unterminated string");
  return null;
};

const parseKey = (reader: Reader): readonly [string, ...string[]] => {
  const part = parseLineString(reader) ?? take(reader, TOKENS.bareKey)?.[0] ?? fail(reader, "Invalid initial character for a key part");
  take(reader, TOKENS.blank);
  if (!takeText(reader, ".")) return [part];
  take(reader, TOKENS.blank);
  return [part, ...parseKey(reader)];
};

const assign = (reader: Reader, table: TomlTable, path: readonly string[], value: TomlValue, at: number): void => {
  const [key = "", ...rest] = path;
  const existing = table[key];
  if (rest.length === 0) {
    if (existing !== undefined) fail(reader, "Cannot overwrite a value", at);
    table[key] = value;
    return;
  }
  if (existing === undefined) {
    const child = newTable(reader, "dotted");
    table[key] = child;
    assign(reader, child, rest, value, at);
  } else if (isTable(existing) && reader.origins.get(existing) === "dotted") {
    assign(reader, existing, rest, value, at);
  } else {
    fail(reader, "Cannot overwrite a value", at);
  }
};

const parsePair = (reader: Reader, table: TomlTable): void => {
  const path = parseKey(reader);
  if (!takeText(reader, "=")) fail(reader, "Expected '=' after a key in a key/value pair");
  take(reader, TOKENS.blank);
  const value = parseValue(reader);
  assign(reader, table, path, value, reader.at);
};

const parseArray = (reader: Reader): TomlValue[] => {
  const values: TomlValue[] = [];
  take(reader, TOKENS.blankLines);
  while (!takeText(reader, "]")) {
    values[values.length] = parseValue(reader);
    take(reader, TOKENS.blankLines);
    if (!takeText(reader, ",") && !reader.text.startsWith("]", reader.at)) fail(reader, "Unclosed array");
    take(reader, TOKENS.blankLines);
  }
  return values;
};

const parseInlineTable = (reader: Reader): TomlTable => {
  const table = newTable(reader, "inline");
  take(reader, TOKENS.blank);
  if (takeText(reader, "}")) return table;
  do {
    take(reader, TOKENS.blank);
    parsePair(reader, table);
    take(reader, TOKENS.blank);
  } while (takeText(reader, ","));
  return takeText(reader, "}") ? table : fail(reader, "Unclosed inline table");
};

const parseScalar = (reader: Reader): TomlValue | null => {
  const start = reader.at;
  const word = take(reader, TOKENS.boolean);
  if (word) return word[0] === "true";
  const date = take(reader, TOKENS.dateTime);
  if (date) {
    const valid = Number(date[1]) > 0 && Number(date[3]) <= daysInMonth(Number(date[1]), Number(date[2]));
    return valid ? new TomlDateTime(date[0]) : fail(reader, "Invalid date or datetime", start);
  }
  const time = take(reader, TOKENS.time);
  if (time) return new TomlDateTime(time[0]);
  const special = take(reader, TOKENS.special);
  if (special) return (special[1] === "-" ? -1 : 1) * (special[2] === "inf" ? Infinity : NaN);
  const radix = take(reader, TOKENS.radix);
  if (radix) return integer(radix[0].replaceAll("_", ""));
  const decimal = take(reader, TOKENS.decimal);
  if (decimal) {
    const digits = decimal[0].replaceAll("_", "");
    return decimal[1] ? Number(digits) : integer(digits);
  }
  return null;
};

const parseValue = (reader: Reader): TomlValue => {
  const string = parseString(reader);
  if (string !== null) return string;
  if (takeText(reader, "[")) return parseArray(reader);
  if (takeText(reader, "{")) return parseInlineTable(reader);
  return parseScalar(reader) ?? fail(reader, "Invalid value");
};

/** Follow every part of a header but the last, creating the tables it implies. */
const descend = (reader: Reader, table: TomlTable, path: readonly string[], at: number): TomlTable => {
  const [key, ...rest] = path;
  if (key === undefined) return table;
  const existing = table[key];
  if (existing === undefined) {
    const child = newTable(reader, "implicit");
    table[key] = child;
    return descend(reader, child, rest, at);
  }
  const next = Array.isArray(existing) ? reader.tableArrays.get(existing)?.at(-1) : existing;
  return isTable(next) && reader.origins.get(next) !== "inline"
    ? descend(reader, next, rest, at)
    : fail(reader, "Cannot overwrite a value", at);
};

const openTable = (reader: Reader, root: TomlTable, path: readonly string[], at: number): TomlTable => {
  const parent = descend(reader, root, path.slice(0, -1), at);
  const key = path.at(-1) ?? "";
  const existing = parent[key];
  if (existing === undefined) {
    const table = newTable(reader, "header");
    parent[key] = table;
    return table;
  }
  if (isTable(existing) && reader.origins.get(existing) === "implicit") {
    reader.origins.set(existing, "header");
    return existing;
  }
  return fail(reader, "Cannot declare a table twice", at);
};

const appendTable = (reader: Reader, root: TomlTable, path: readonly string[], at: number): TomlTable => {
  const parent = descend(reader, root, path.slice(0, -1), at);
  const key = path.at(-1) ?? "";
  const existing = parent[key];
  const table = newTable(reader, "header");
  if (existing === undefined) {
    const tables = [table];
    reader.tableArrays.set(tables, tables);
    parent[key] = tables;
    return table;
  }
  const tables = Array.isArray(existing) ? reader.tableArrays.get(existing) : undefined;
  if (tables === undefined) return fail(reader, "Cannot overwrite a value", at);
  tables[tables.length] = table;
  return table;
};

const parseHeader = (reader: Reader, root: TomlTable): TomlTable => {
  const start = reader.at;
  const array = takeText(reader, "[[");
  if (!array) takeText(reader, "[");
  take(reader, TOKENS.blank);
  const path = parseKey(reader);
  if (!takeText(reader, array ? "]]" : "]")) fail(reader, `Expected '${array ? "]]" : "]"}' at the end of a table declaration`);
  return array ? appendTable(reader, root, path, start) : openTable(reader, root, path, start);
};

const parseDocument = (text: string): TomlTable => {
  const reader: Reader = { text, origins: new WeakMap(), tableArrays: new WeakMap(), at: 0 };
  const root = newTable(reader, "header");
  const current = { table: root };
  while (reader.at < reader.text.length) {
    take(reader, TOKENS.blank);
    if (reader.text.startsWith("[", reader.at)) {
      current.table = parseHeader(reader, root);
    } else if (reader.at < reader.text.length && !reader.text.startsWith("\n", reader.at) && !reader.text.startsWith("#", reader.at)) {
      parsePair(reader, current.table);
    }
    take(reader, TOKENS.blank);
    take(reader, TOKENS.comment);
    if (reader.at < reader.text.length && !takeText(reader, "\n")) fail(reader, "Expected newline or end of document after a statement");
  }
  return root;
};

export const parseToml = (source: string): TomlResult => {
  try {
    return { ok: true, table: parseDocument(source.replaceAll("\r\n", "\n")) };
  } catch (error) {
    return { ok: false, error: error instanceof Error ? error.message : String(error) };
  }
};
