// Run with node --test tests/role-contract/role_contract_test.ts
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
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
  fix?: Readonly<{ status: string; error?: string; not_restored?: readonly string[]; planned_changes?: readonly unknown[] }>;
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
    ['fs.rmSync(".zpkg.lock", { force: true }); fs.mkdirSync(".zpkg.lock")', /did not create/],
  ];
  failures.forEach(([source, error]) => {
    const result = run("fix", root, "--lock-command", lockCommand(root, source)[0]);
    assert.deepEqual([result.status, result.report?.fix?.status], [2, "rolled-back"]);
    assert.match(result.report?.fix?.error ?? "", error);
    assert.deepEqual([client, library, lock].map((path) => readFileSync(path, "utf8")), before);
    assert.deepEqual(readdirSync(join(root, "demo-lib")), [".zpkg.toml"]);
  });
  assert.match(run("fix", root, "--lock-command", "no-such-program-here").report?.fix?.error ?? "", /did not start/);
  assert.match(run("fix", root, "--dry-run", "--lock-command", '"open').stderr, /closed quotes/);
});

inFolder("links below the folder are not followed", (root) => {
  const scanned = join(root, "scanned");
  write(scanned, "demo-interfaces");
  const outside = write(root, "demo-clients", { dependencies: {} });
  const before = readFileSync(outside, "utf8");
  // Two links back to the folder would otherwise never end.
  [["store", join(root, "demo-clients")], ["one", ".."], ["two", ".."]].forEach(([name = "", target = ""]) =>
    symlinkSync(target, join(scanned, "demo-interfaces", name)),
  );
  mkdirSync(join(scanned, "linked"));
  symlinkSync(outside, join(scanned, "linked", ".zpkg.toml"));
  const result = run("fix", scanned, "--lock-command", lockCommand(root)[0]);
  assert.deepEqual([result.status, result.report?.fix?.status], [0, "clean"]);
  assert.equal(readFileSync(outside, "utf8"), before);
});

inFolder("nothing changes when a failure could not be undone or reported", (root) => {
  write(root, "demo-interfaces");
  const client = write(root, "demo-clients", { dependencies: {} });
  const before = readFileSync(client, "utf8");
  const [command, counter] = lockCommand(root);
  assert.match(run("fix", root, "--lock-command", command, "--output", join(root, "no", "x.json")).stderr, /ENOENT/);
  assert.match(run("fix", root, "--lock-command", command, "--output", client).stderr, /must not be a manifest/);
  chmodSync(join(root, "demo-clients"), 0o555);
  const closed = run("fix", root, "--lock-command", command);
  chmodSync(join(root, "demo-clients"), 0o755);
  assert.deepEqual([closed.report?.fix?.status, closed.report?.fix?.not_restored], ["rolled-back", []]);
  writeFileSync(join(root, "shared.lock"), "shared");
  symlinkSync("../shared.lock", join(root, "demo-clients", ".zpkg.lock"));
  assert.match(run("fix", root, "--lock-command", command).stderr, /\.zpkg\.lock is not an ordinary file/);
  rmSync(join(root, "demo-clients", ".zpkg.lock"));
  const inline = write(root, "demo-lib", { lines: ["[x]"] });
  writeFileSync(inline, `dependencies = {}\n${readFileSync(inline, "utf8")}`);
  assert.ok(run("fix", root, "--lock-command", command).stderr.startsWith(`${inline}: `));
  assert.equal(readFileSync(client, "utf8"), before);
  assert.ok(!existsSync(counter));
});

inFolder("one file that cannot be put back does not stop the others", (root) => {
  write(root, "demo-interfaces");
  const client = write(root, "demo-clients", { dependencies: {} });
  const library = write(root, "demo-lib", { dependencies: {} });
  const before = readFileSync(library, "utf8");
  const source = 'if (process.cwd().endsWith("lib")) process.exit(1); fs.writeFileSync(".zpkg.lock", ""); fs.chmodSync(".", 0o555)';
  const result = run("fix", root, "--lock-command", lockCommand(root, source)[0]);
  chmodSync(join(root, "demo-clients"), 0o755);
  assert.deepEqual([result.status, result.report?.fix?.status], [2, "rollback-failed"]);
  assert.match(result.report?.fix?.error ?? "", /exit code 1/);
  assert.equal(result.report?.fix?.not_restored?.length, 2);
  assert.ok(result.stderr.includes(`not put back: ${client}`), result.stderr);
  assert.equal(readFileSync(library, "utf8"), before);
});

/** Ends a fix by a signal to the whole group, as with Ctrl-C, or only to the program itself. */
const interrupt = async (group: boolean, signals: readonly NodeJS.Signals[], source: string): Promise<void> => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "zed-roles-")));
  try {
    write(root, "demo-interfaces");
    const client = write(root, "demo-clients", { dependencies: {} });
    write(root, "demo-lib", { dependencies: {} });
    const before = readFileSync(client, "utf8");
    const [command, counter] = lockCommand(root, `${source}; console.log("started"); setTimeout(() => {}, 60_000)`);
    const child = spawn(process.execPath, [TOOL, "fix", root, "--lock-command", command], { detached: true, stdio: ["ignore", "pipe", "pipe"] });
    const pid = child.pid ?? assert.fail("the tool did not start");
    child.stderr.once("data", () => signals.forEach((signal, index) => setTimeout(() => process.kill(group ? -pid : pid, signal), index * 300)));
    const output = child.stdout.toArray();
    const status = await new Promise((resolve) => child.once("close", resolve));
    const report: Report = JSON.parse(Buffer.concat(await output).toString());
    assert.deepEqual([status, report.fix?.status, report.fix?.error], [2, "rolled-back", `stopped by ${signals.at(-1)}`]);
    assert.equal(readFileSync(client, "utf8"), before);
    assert.equal(readFileSync(counter, "utf8"), "1", "no other lock command may start");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
};

test("an interrupted fix puts every file back", async () => {
  const succeeds = 'process.on("SIGINT", () => { fs.writeFileSync(".zpkg.lock", ""); process.exit(0); })';
  await interrupt(true, ["SIGINT"], "");
  await interrupt(true, ["SIGINT"], succeeds);
  await interrupt(false, ["SIGTERM"], "");
  await interrupt(false, ["SIGTERM", "SIGINT"], 'process.on("SIGTERM", () => {})');
});

inFolder("a lock command that removes a manifest fails", (root) => {
  write(root, "demo-interfaces");
  const client = write(root, "demo-clients", { dependencies: {} });
  const before = readFileSync(client, "utf8");
  const lock = 'fs.writeFileSync(".zpkg.lock", ""); fs.rmSync(".zpkg.toml")';
  [lock, `${lock}; fs.mkdirSync(".zpkg.toml")`, `${lock}; fs.symlinkSync("../demo-interfaces/.zpkg.toml", ".zpkg.toml")`].forEach((source) => {
    const result = run("fix", root, "--lock-command", lockCommand(root, source)[0]);
    assert.deepEqual([result.status, result.report?.fix?.status], [2, "rolled-back"], source);
    assert.match(result.report?.fix?.error ?? "", /removed or broke/);
    assert.equal(readFileSync(client, "utf8"), before);
  });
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
    ['[dependencies]\n"c/d" = "1"\n\n# next\n[x]\ny = 1\n', '[dependencies]\n"c/d" = "1"\n"a/b" = "^2"\n\n# next\n[x]\ny = 1\n'],
    ['x = 1\r\ny = 2\n[dependencies]\n"a/b" = "1"\n"c/d" = "1"', 'x = 1\r\ny = 2\n[dependencies]\n"a/b" = "^2"\n"c/d" = "1"'],
    ['[dependencies]\n"c/d" = "1"', '[dependencies]\n"c/d" = "1"\n"a/b" = "^2"\n'],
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
