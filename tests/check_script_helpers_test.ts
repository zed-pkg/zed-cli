// Run with node --test tests/check_script_helpers_test.ts
import assert from "node:assert/strict";
import { test } from "node:test";
import { gunzipSync } from "node:zlib";
import { tarGz } from "../scripts/lib/tar.ts";
import { parseToml, TomlDateTime } from "../scripts/lib/toml.ts";

const plain = (source: string): unknown => {
  const result = parseToml(source);
  assert.ok(result.ok, result.ok ? "" : result.error);
  return JSON.parse(
    JSON.stringify(result.table, (_key, value: unknown) => {
      if (value instanceof TomlDateTime) return value.text;
      return typeof value === "bigint" ? String(value) : value;
    }),
  );
};

test("reads tables, dotted keys, arrays of tables and inline tables", () => {
  assert.deepEqual(
    plain('a.b = 1\r\n[t.u]\nx = { y.z = true, w = [1, [2,], # c\n ] }\n[[l]]\nn = 1\n[[l]]\n[l.m]\nk = "v"\n[t]\nq = 2\n'),
    { a: { b: 1 }, t: { u: { x: { y: { z: true }, w: [1, [2]] } }, q: 2 }, l: [{ n: 1 }, { m: { k: "v" } }] },
  );
});

test("reads every kind of string", () => {
  assert.deepEqual(
    plain(`a = "q\\"\\u00e9\\U0001F600"\nb = 'c:\\d'\nc = """\none \\\n   two""""\nd = '''\n'x''''\n"k k" = ""\n`),
    { a: 'q"é😀', b: "c:\\d", c: 'one two"', d: "'x'", "k k": "" },
  );
});

test("reads numbers and dates", () => {
  assert.deepEqual(
    plain("a = 1_000\nb = 0xff\nc = -1.5e3\nd = 9223372036854775807\ne = 1979-05-27T07:32:00Z\nf = 07:32:00\n"),
    { a: 1000, b: 255, c: -1500, d: "9223372036854775807", e: "1979-05-27T07:32:00Z", f: "07:32:00" },
  );
});

test("treats names of object members as ordinary keys", () => {
  const result = parseToml("[parse]\n__proto__ = 1\n");
  assert.ok(result.ok);
  assert.equal("constructor" in result.table, false);
  assert.deepEqual(Object.keys(result.table["parse"] ?? {}), ["__proto__"]);
});

const INVALID: readonly (readonly [string, string])[] = [
  ["a repeated key", "a = 1\na = 2"],
  ["a repeated table", "[a]\n[a]"],
  ["a header that reopens a dotted table", "a.b = 1\n[a]"],
  ["a header inside an inline table", "a = {}\n[a.b]"],
  ["a header inside a plain array", "a = []\n[[a]]"],
  ["a dotted key into a table from a header", "[a.b]\n[a]\nb.c = 1"],
  ["an unclosed header", "[a"],
  ["an unclosed array", "a = [1"],
  ["a trailing comma in an inline table", "a = { b = 1, }"],
  ["a newline in an inline table", "a = { b = 1\n}"],
  ["a newline in a string", 'a = "b\nc"'],
  ["an unknown escape", 'a = "\\q"'],
  ["an escaped surrogate", 'a = "\\ud800"'],
  ["a leading zero", "a = 01"],
  ["an impossible date", "a = 2023-02-29"],
  ["two pairs on one line", "a = 1 b = 2"],
  ["a missing value", "a ="],
  ["a control character", "a = 1 # \u0001"],
  ["a lone carriage return", "a = 1\rb = 2"],
];

for (const [name, source] of INVALID) {
  test(`refuses ${name}`, () => assert.equal(parseToml(source).ok, false));
}

test("says where a document is wrong", () => {
  const result = parseToml("a = 1\n[b\n");
  assert.equal(result.ok ? "" : result.error, "Expected ']' at the end of a table declaration (at line 2, column 3)");
});

test("writes tar entries exactly as given", () => {
  const tar = gunzipSync(
    tarGz([
      { kind: "file", path: "package/../escape", contents: "x".repeat(513) },
      { kind: "symlink", path: "package/link", target: "/tmp" },
    ]),
  );
  const field = (at: number, size: number): string => tar.toString("latin1", at, at + size).replace(/\0.*$/s, "");
  const link = 512 + 1024;
  assert.equal(tar.length, link + 512 + 1024);
  assert.deepEqual([field(0, 100), field(124, 12), field(156, 1)], ["package/../escape", "00000001001", "0"]);
  assert.deepEqual([field(link, 100), field(link + 156, 1), field(link + 157, 100)], ["package/link", "2", "/tmp"]);
  for (const at of [0, link]) {
    const header = Buffer.from(tar.subarray(at, at + 512));
    const stored = Number.parseInt(field(at + 148, 8), 8);
    header.fill(" ", 148, 156);
    assert.equal(header.reduce((sum, byte) => sum + byte, 0), stored);
  }
});
