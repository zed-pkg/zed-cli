// Run with node --test tests/role-contract/role_contract_test.ts
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { setDependencies } from "../../tools/role-contract/manifest-edit.ts";

const TOOL = fileURLToPath(new URL("../../tools/role-contract/zed-role-contract.ts", import.meta.url));
const INTERFACES = "acme/demo-interfaces";

type Result = Readonly<{ status: number | null; stderr: string; report: Report | null }>;
type Report = Readonly<{
  ok: boolean;
  findings: readonly Readonly<{ code: string; message: string }>[];
  fix?: Readonly<{ status: string; error?: string; planned_changes?: readonly unknown[] }>;
}>;
type Fields = Readonly<{ version?: string; dependencies?: Readonly<Record<string, string>>; lines?: readonly string[] }>;

const inFolder = (name: string, body: (root: string) => void): void => {
  test(name, () => {
    const root = realpathSync(mkdtempSync(join(tmpdir(), "zed-roles-")));
    try {
      body(root);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
};

const run = (...args: readonly string[]): Result => {
  const { status, stdout, stderr } = spawnSync(process.execPath, [TOOL, ...args], { encoding: "utf8" });
  return { status, stderr, report: stdout.startsWith("{") ? JSON.parse(stdout) : null };
};

const codes = ({ report }: Result): readonly string[] => report?.findings.map(({ code }) => code) ?? [];

const write = (root: string, name: string, { version = "1.2.3", dependencies, lines = [] }: Fields = {}): string => {
  mkdirSync(join(root, name), { recursive: true });
  const path = join(root, name, ".zpkg.toml");
  const table = dependencies ? ["", "[dependencies]", ...Object.entries(dependencies).map(([key, value]) => `"${key}" = "${value}"`)] : [];
  const text = ["# top", "[package]", 'org = "acme"', `name = "${name}"`, `version = "${version}"`, ...lines, ...table, ""];
  writeFileSync(path, text.join("\n"));
  return path;
};

/** A lock command that counts its runs, or fails. */
const lockCommand = (root: string, source = 'fs.writeFileSync(".zpkg.lock", "schema = 1\\n")'): readonly [string, string] => {
  const script = join(root, "lock it.cjs");
  const counter = join(root, "count.txt");
  writeFileSync(script, `const fs = require("fs"); fs.appendFileSync(${JSON.stringify(counter)}, "1"); ${source};\n`);
  return [`"${process.execPath}" '${script}'`, counter];
};

inFolder("a complete family passes", (root) => {
  write(root, "demo-interfaces");
  write(root, "demo-lib", { dependencies: { [INTERFACES]: "^1.2.3" } });
  write(root, "demo-clients", { dependencies: { [INTERFACES]: "^1.2.3" } });
  write(root, "demo-cli", { dependencies: { "acme/demo-clients": "^1.2.3", [INTERFACES]: "^1.2.3", "acme/demo-lib": "^1.2.3" } });
  const result = run("check", root);
  assert.deepEqual([result.status, codes(result), result.report?.ok], [0, [], true]);
});

inFolder("each fault has its own code", (root) => {
  const cases: readonly (readonly [string, string])[] = [
    ["MANIFEST_INVALID", "x ="],
    ["PACKAGE_TABLE_MISSING", "x = 1"],
    ["PACKAGE_IDENTITY_INVALID", '[package]\norg = "a"\nname = "b-lib"\nversion = 1'],
    ["ROLE_AMBIGUOUS", '[package]\norg = "a"\nname = "toolbox"\nversion = "1"'],
    ["ROLE_INVALID", '[package]\norg = "a"\nname = "b-lib"\nversion = "1"\nrole = "constructor"'],
    ["DEPENDENCIES_INVALID", 'dependencies = 1\n[package]\norg = "a"\nname = "b-lib"\nversion = "1"'],
    ["DEPENDENCY_VALUE_INVALID", '[package]\norg = "a"\nname = "b-lib"\nversion = "1"\n[dependencies]\nx = 1'],
  ];
  cases.forEach(([code, text]) => {
    writeFileSync(join(root, ".zpkg.toml"), text);
    const result = run("check", root);
    assert.equal(result.status, 2);
    assert.ok(codes(result).includes(code), `${code}: ${codes(result)}`);
    assert.equal(run("audit", root).status, 0);
  });
  rmSync(join(root, ".zpkg.toml"));
  assert.deepEqual(codes(run("check", root)), ["NO_MANIFESTS"]);
});

inFolder("explicit metadata names the role of any package", (root) => {
  write(root, "toolbox", { lines: ['role = "interfaces"', 'family = "demo"'] });
  write(root, "demo-clients", { dependencies: { "acme/toolbox": "^1.2.3" } });
  assert.equal(run("check", root).status, 0);
});

inFolder("missing producers, conflicts and circles are found", (root) => {
  write(root, "demo-cli");
  assert.deepEqual(codes(run("audit", root)), ["PRODUCER_MISSING", "PRODUCER_MISSING", "PRODUCER_MISSING"]);
  write(root, "demo-interfaces", { dependencies: { "acme/demo-lib": "^1.2.3" } });
  write(root, "demo-lib", { dependencies: { [INTERFACES]: "^1.2.3" } });
  write(root, "demo-libs", { dependencies: { [INTERFACES]: "^1.2.3" } });
  const { report } = run("audit", root);
  const messages = report?.findings.map(({ code, message }) => `${code} ${message}`) ?? [];
  assert.ok(messages.includes(`DEPENDENCY_CYCLE ${INTERFACES} -> acme/demo-lib -> ${INTERFACES}`), messages.join("\n"));
  assert.ok(messages.some((text) => text.startsWith("ROLE_CONFLICT role conflicts with acme/demo-lib at ")), messages.join("\n"));
});

inFolder("fix adds and replaces versions, refreshes locks and runs only once", (root) => {
  write(root, "demo-interfaces", { version: "4.5.6" });
  const added = write(root, "demo-clients", { lines: ["", "[targets.rust]", 'dir = "rust" # inline'] });
  const stale = write(root, "demo-lib");
  writeFileSync(stale, `${readFileSync(stale, "utf8")}[dependencies]\r\n'${INTERFACES}'  =  '^1.0.0' # keep\r\n`.replaceAll(/\r?\n/g, "\r\n"));
  chmodSync(stale, 0o664);
  const [command, counter] = lockCommand(root);
  const output = join(root, "fix.json");
  const fix = ["fix", root, "--lock-command", command, "--output", output];
  assert.equal(run(...fix).status, 0);
  const first: Report = JSON.parse(readFileSync(output, "utf8"));
  assert.deepEqual([first.fix?.status, first.ok, first.fix?.planned_changes?.length], ["applied", true, 2]);
  assert.match(readFileSync(added, "utf8"), /^# top\n[^]*dir = "rust" # inline\n\n\[dependencies\]\n"acme\/demo-interfaces" = "\^4\.5\.6"\n$/);
  assert.ok(readFileSync(stale, "utf8").endsWith(`[dependencies]\r\n'${INTERFACES}'  =  "^4.5.6" # keep\r\n`));
  assert.equal(statSync(stale).mode & 0o777, 0o664);
  assert.ok(existsSync(join(root, "demo-clients", ".zpkg.lock")));
  assert.equal(readFileSync(counter, "utf8"), "11");
  assert.equal(run(...fix).status, 0);
  assert.equal(JSON.parse(readFileSync(output, "utf8")).fix.status, "clean");
  assert.equal(readFileSync(counter, "utf8"), "11");
});

inFolder("a plan and a blocked fix change nothing", (root) => {
  const client = write(root, "demo-clients", { dependencies: {} });
  const before = readFileSync(client);
  const [command, counter] = lockCommand(root);
  const blocked = run("fix", root, "--lock-command", command);
  assert.deepEqual([blocked.status, blocked.report?.fix?.status], [2, "blocked"]);
  write(root, "demo-interfaces");
  const planned = run("fix", root, "--dry-run", "--lock-command", command);
  assert.deepEqual([planned.status, planned.report?.fix?.status], [0, "planned"]);
  assert.deepEqual(readFileSync(client), before);
  assert.ok(!existsSync(counter) && !existsSync(join(root, "demo-clients", ".zpkg.lock")));
});

inFolder("every file is put back when the lock command fails", (root) => {
  write(root, "demo-interfaces");
  const client = write(root, "demo-clients", { dependencies: {} });
  const library = write(root, "demo-lib", { dependencies: {} });
  const lock = join(root, "demo-clients", ".zpkg.lock");
  writeFileSync(lock, "original\n");
  const before = [client, library, lock].map((path) => readFileSync(path, "utf8"));
  const failures: readonly (readonly [string, RegExp])[] = [
    ['fs.writeFileSync(".zpkg.lock", "new"); if (process.cwd().endsWith("lib")) process.exit(9)', /failed with exit code 9/],
    ["", /did not create/],
  ];
  failures.forEach(([source, error]) => {
    const result = run("fix", root, "--lock-command", lockCommand(root, source)[0]);
    assert.deepEqual([result.status, result.report?.fix?.status], [2, "rolled-back"]);
    assert.match(result.report?.fix?.error ?? "", error);
    assert.deepEqual([client, library, lock].map((path) => readFileSync(path, "utf8")), before);
    assert.deepEqual(readdirSync(join(root, "demo-lib")), [".zpkg.toml"]);
  });
  assert.match(run("fix", root, "--lock-command", "no-such-program-here").report?.fix?.error ?? "", /did not start/);
  assert.match(run("fix", root, "--lock-command", '"open').report?.fix?.error ?? "", /closed quotes/);
});

inFolder("unclear commands are refused", (root) => {
  [["check"], ["repair", root], ["check", root, "--dry-run"], ["check", root, "--other"], ["check", join(root, "missing")]].forEach((args) => {
    const result = run(...args);
    assert.equal(result.status, 2, args.join(" "));
    assert.ok(result.stderr !== "" && result.report === null, args.join(" "));
  });
});

test("only the asked values change in a manifest", () => {
  const updates = new Map([["a/b", "^2"]]);
  const cases: readonly (readonly [string, string])[] = [
    ["", '[dependencies]\n"a/b" = "^2"\n'],
    ["x = 1", 'x = 1\n\n[dependencies]\n"a/b" = "^2"\n'],
    ["[dependencies]", '[dependencies]\n"a/b" = "^2"\n'],
    ['[ dependencies ] # c\n"a\\u002Fb"="^1"#d\n', '[ dependencies ] # c\n"a\\u002Fb"="^2"#d\n'],
    ['[dependencies]\n"c/d" = "1"\n\n# next\n[x]\ny = 1\n', '[dependencies]\n"c/d" = "1"\n\n# next\n"a/b" = "^2"\n[x]\ny = 1\n'],
    ['[dependencies]\n"c/d" = "1"\n\n[[x]]\ny = 1\n', '[dependencies]\n"c/d" = "1"\n"a/b" = "^2"\n\n[[x]]\ny = 1\n'],
  ];
  cases.forEach(([before, after]) => assert.equal(setDependencies(before, updates), after));
  // Forms that an edit by lines would break are refused.
  [
    'dependencies = { "a/b" = "^1" }\n',
    'x = """\n[dependencies]\n"a/b" = "^1"\n"""\n',
    "[dependencies]\n\"a/b\" = '''^1'''\n",
    '[dependencies]\nx = """\n"a/b" = "^1"\n"""\n',
  ].forEach((text) => assert.throws(() => setDependencies(text, updates), /by hand|not valid TOML/, text));
});
