/**
 * Audit and repair role-based zed package dependencies:
 *   node tools/role-contract/zed-role-contract.ts audit|check|fix <folder>...
 * Every expected dependency comes from the `.zpkg.toml` of a producer in the scanned folders. `fix`
 * edits the manifests, refreshes each lock with a command, checks the result, and puts every file
 * back if anything fails.
 */
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import { chmodSync, closeSync, lstatSync, openSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { argv } from "node:process";
import { setImmediate } from "node:timers/promises";
import { parseArgs } from "node:util";
import { printErrorLine, printLine } from "../../scripts/lib/harness.ts";
import { isTable, parseToml } from "../../scripts/lib/toml.ts";
import type { TomlTable, TomlValue } from "../../scripts/lib/toml.ts";
import { setDependencies } from "./manifest-edit.ts";

const USAGE =
  "usage: node tools/role-contract/zed-role-contract.ts audit|check|fix <folder>... [--output <file>] [--dry-run] [--lock-command <command>]";
const MANIFEST = ".zpkg.toml";
const LOCK = ".zpkg.lock";

const REQUIRED_ROLES: ReadonlyMap<string, readonly string[]> = new Map([
  ["interfaces", []],
  ["clients", ["interfaces"]],
  ["lib", ["interfaces"]],
  ["server", ["interfaces", "lib"]],
  ["cli", ["clients", "interfaces", "lib"]],
  ["mcp", ["clients", "interfaces", "lib"]],
  ["e2e", ["clients", "lib", "interfaces", "cli"]],
]);

const ROLE_SUFFIXES: readonly (readonly [string, string])[] = [
  ["-mcp-server.rs", "mcp"],
  ["-api-server.rs", "server"],
  ["-web-server.rs", "server"],
  ["-interfaces", "interfaces"],
  ["-clients", "clients"],
  ["-libs", "lib"],
  ["-lib", "lib"],
  ["-cli", "cli"],
  ["-e2e", "e2e"],
];

const EDITABLE: ReadonlySet<string> = new Set(["DEPENDENCY_MISSING", "DEPENDENCY_CONSTRAINT_STALE"]);

type Package = Readonly<{
  manifest: string;
  org: string;
  name: string;
  version: string;
  family: string | null;
  role: string | null;
  role_source: string;
  dependencies: Readonly<Record<string, string>>;
  coordinate: string;
}>;
type Finding = Readonly<{ code: string; manifest: string; message: string; dependency: string | null }>;
type Change = Readonly<{ manifest: string; dependency: string; previous: string | null; expected: string }>;
type Cohort = Readonly<{ packages: readonly Package[]; findings: readonly Finding[] }>;
type Loaded = Readonly<{ found: Package | null; findings: readonly Finding[] }>;
type Options = Readonly<{ roots: readonly string[]; output: string | undefined; lockCommand: string; dryRun: boolean }>;

const finding = (code: string, manifest: string, message: string, dependency: string | null = null): Finding => ({
  code,
  manifest,
  message,
  dependency,
});

const order = (left: string, right: string): number => (left === right ? 0 : left < right ? -1 : 1);

const filled = (value: TomlValue | undefined): value is string => typeof value === "string" && value !== "";

const readRole = (manifest: string, name: string, table: TomlTable): Readonly<{
  role: string | null;
  family: string | null;
  source: string;
  findings: readonly Finding[];
}> => {
  const [suffix, inferred] = ROLE_SUFFIXES.find(([ending]) => name.endsWith(ending) && name.length > ending.length) ?? [null, null];
  const family = suffix === null ? null : name.slice(0, -suffix.length);
  const explicit = table.role;
  if (explicit === undefined) return { role: inferred, family, source: inferred === null ? "ambiguous" : "heuristic", findings: [] };
  if (typeof explicit === "string" && REQUIRED_ROLES.has(explicit)) {
    return { role: explicit, family: filled(table.family) ? table.family : family, source: "explicit", findings: [] };
  }
  const shown = typeof explicit === "string" ? JSON.stringify(explicit) : "that is not a text";
  const findings = [finding("ROLE_INVALID", manifest, `unsupported explicit package.role ${shown}`)];
  return { role: null, family, source: "explicit-invalid", findings };
};

const readDependencies = (manifest: string, value: TomlValue): Readonly<{
  dependencies: Readonly<Record<string, string>>;
  findings: readonly Finding[];
}> => {
  if (!isTable(value)) return { dependencies: {}, findings: [finding("DEPENDENCIES_INVALID", manifest, "[dependencies] must be a table")] };
  const all = Object.entries(value);
  const texts = all.filter((entry): entry is [string, string] => typeof entry[1] === "string");
  const message = "dependency identities and constraints must be strings";
  return {
    dependencies: Object.fromEntries(texts),
    findings: texts.length === all.length ? [] : [finding("DEPENDENCY_VALUE_INVALID", manifest, message)],
  };
};

/** Bytes that are not UTF-8 are an error, not replaced. */
const readText = (path: string): string => new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(readFileSync(path));

const loadPackage = (manifest: string): Loaded => {
  const invalid = (code: string, message: string): Loaded => ({ found: null, findings: [finding(code, manifest, message)] });
  const text = attempt(() => readText(manifest));
  if (!text.ok) return invalid("MANIFEST_INVALID", text.error);
  const document = parseToml(text.value);
  if (!document.ok) return invalid("MANIFEST_INVALID", document.error);
  const table = document.table.package;
  if (!isTable(table)) return invalid("PACKAGE_TABLE_MISSING", "missing [package] table");
  const { org, name, version } = table;
  if (!filled(org) || !filled(name) || !filled(version)) {
    return invalid("PACKAGE_IDENTITY_INVALID", "package org, name, and version must be non-empty strings");
  }
  const { role, family, source, findings } = readRole(manifest, name, table);
  const read = readDependencies(manifest, document.table.dependencies ?? {});
  const unclear = "set package.role and package.family explicitly; naming did not identify one canonical role";
  const ambiguous = role === null || family === null ? [finding("ROLE_AMBIGUOUS", manifest, unclear)] : [];
  const { dependencies } = read;
  return {
    found: { manifest, org, name, version, family, role, role_source: source, dependencies, coordinate: `${org}/${name}` },
    findings: [...findings, ...ambiguous, ...read.findings],
  };
};

/**
 * Links below a folder are not followed: installed packages are links into the store that all
 * projects share, and links can lead back to where they are. `readdirSync` with `recursive`
 * follows them.
 */
const findManifests = (folder: string): readonly string[] =>
  readdirSync(folder, { withFileTypes: true }).flatMap((item) => {
    const path = join(folder, item.name);
    if (item.isDirectory()) return findManifests(path);
    return item.isFile() && item.name === MANIFEST ? [path] : [];
  });

const discover = (roots: readonly string[]): readonly string[] => {
  const found = roots.flatMap((root) => {
    const kind = statSync(root, { throwIfNoEntry: false });
    assert.ok(kind, `there is no ${root}`);
    if (!kind.isDirectory()) return basename(root) === MANIFEST ? [root] : [];
    return findManifests(root);
  });
  return [...new Set(found.map((path) => realpathSync(path)))].toSorted(order);
};

const roleKey = (org: string, family: string, role: string): string => JSON.stringify([org, family, role]);

const indexProducers = (packages: readonly Package[]): Readonly<{
  producers: ReadonlyMap<string, Package>;
  findings: readonly Finding[];
}> => {
  const groups = Map.groupBy(
    packages.filter(({ family, role }) => family !== null && role !== null),
    ({ org, family, role }) => roleKey(org, family ?? "", role ?? ""),
  );
  const producers = new Map([...groups].flatMap(([key, [first]]) => (first ? [[key, first] as const] : [])));
  const findings = [...groups.values()].flatMap(([first, ...others]) =>
    others.map(({ manifest }) => finding("ROLE_CONFLICT", manifest, `role conflicts with ${first?.coordinate} at ${first?.manifest}`)),
  );
  return { producers, findings };
};

const auditConsumer = (consumer: Package, producers: ReadonlyMap<string, Package>): readonly Finding[] => {
  const { org, family, role, manifest, dependencies } = consumer;
  if (family === null || role === null) return [];
  return (REQUIRED_ROLES.get(role) ?? []).flatMap((required) => {
    const producer = producers.get(roleKey(org, family, required));
    if (!producer) return [finding("PRODUCER_MISSING", manifest, `no scanned producer supplies role '${required}' for family '${family}'`)];
    const expected = `^${producer.version}`;
    const name = producer.coordinate;
    const actual = Object.hasOwn(dependencies, name) ? dependencies[name] : undefined;
    if (actual === undefined) return [finding("DEPENDENCY_MISSING", manifest, `requires scanned producer ${name} at ${expected}`, name)];
    const stale = `expected '${expected}' from producer manifest, found '${actual}'`;
    return actual === expected ? [] : [finding("DEPENDENCY_CONSTRAINT_STALE", manifest, stale, name)];
  });
};

/** One finding for each dependency that leads back to a package on the way to it. */
const findCycles = (packages: readonly Package[]): readonly Finding[] => {
  const byName = new Map(packages.map((item) => [item.coordinate, item]));
  const done = new Set<string>();
  const visit = (item: Package, trail: readonly string[]): readonly Finding[] => {
    const at = trail.indexOf(item.coordinate);
    if (at >= 0) return [finding("DEPENDENCY_CYCLE", item.manifest, [...trail.slice(at), item.coordinate].join(" -> "))];
    if (done.has(item.coordinate)) return [];
    const found = Object.keys(item.dependencies).flatMap((name) => {
      const next = byName.get(name);
      return next ? visit(next, [...trail, item.coordinate]) : [];
    });
    done.add(item.coordinate);
    return found;
  };
  return [...byName.values()].toSorted((left, right) => order(left.coordinate, right.coordinate)).flatMap((item) => visit(item, []));
};

const loadCohort = (roots: readonly string[]): Cohort => {
  const loaded = discover(roots).map(loadPackage);
  const packages = loaded.flatMap(({ found }) => (found ? [found] : []));
  const { producers, findings } = indexProducers(packages);
  const all = [
    ...loaded.flatMap((item) => item.findings),
    ...(loaded.length === 0 ? [finding("NO_MANIFESTS", "", `no ${MANIFEST} manifests found`)] : []),
    ...findings,
    ...packages.flatMap((item) => auditConsumer(item, producers)),
    ...findCycles(packages),
  ];
  const sorted = all.toSorted(
    (left, right) =>
      order(left.manifest, right.manifest) || order(left.code, right.code) || order(left.dependency ?? "", right.dependency ?? ""),
  );
  return { packages, findings: sorted };
};

const planChanges = ({ packages, findings }: Cohort): readonly Change[] =>
  findings
    .map(({ manifest, dependency }) => {
      const consumer = packages.find((item) => item.manifest === manifest);
      const producer = packages.find((item) => item.coordinate === dependency && item.role !== null && item.family === consumer?.family);
      assert.ok(consumer && producer, `${dependency} has no scanned producer for ${manifest}`);
      const previous = consumer.dependencies[producer.coordinate] ?? null;
      return { manifest, dependency: producer.coordinate, previous, expected: `^${producer.version}` };
    })
    .toSorted((left, right) => order(left.manifest, right.manifest) || order(left.dependency, right.dependency));

/** Replace a file in one step. */
const replaceFile = (path: string, content: string | Uint8Array, mode: number): void => {
  const temporary = `${path}.${process.pid}.tmp`;
  try {
    writeFileSync(temporary, content, { flag: "wx", flush: true });
    chmodSync(temporary, mode & 0o777);
    renameSync(temporary, path);
  } finally {
    rmSync(temporary, { force: true });
  }
};

type Attempt<T> = Readonly<{ ok: true; value: T }> | Readonly<{ ok: false; error: string }>;

const attempt = <T>(action: () => T): Attempt<T> => {
  try {
    return { ok: true, value: action() };
  } catch (error) {
    return { ok: false, error: error instanceof Error ? error.message : String(error) };
  }
};

const WORD = /(?:[^ \t\r\n"'\\]|\\.|"(?:[^"\\]|\\.)*"|'[^']*')+/gs;

/** Split a command like a POSIX shell, without running one: only quotes and backslashes count. */
const splitCommand = (text: string): readonly string[] => {
  const words = text.match(WORD) ?? [];
  const rest = text.replace(WORD, "");
  assert.ok(words.length > 0 && rest.trim() === "", "--lock-command must be a command with closed quotes");
  return words.map((word) =>
    word.replace(/\\(.)|"((?:[^"\\]|\\.)*)"|'([^']*)'/gs, (_all, escaped?: string, double?: string, single?: string) =>
      escaped ?? single ?? (double ?? "").replace(/\\(["\\$`])/g, "$1"),
    ),
  );
};

type Ending = Readonly<{ code: number | null; signal: string | null; error?: string }>;

/**
 * Runs lock commands until one of them fails or this program is asked to stop. It then passes the
 * signal on, and a second signal kills the command.
 */
const lockRunner = (command: string): Readonly<{ run: (folder: string) => Promise<void>; close: () => void }> => {
  const [program = "", ...rest] = splitCommand(command);
  const state: { child: ChildProcess | null; stopped: string | null } = { child: null, stopped: null };
  const stop = (signal: NodeJS.Signals): void => {
    state.child?.kill(state.stopped === null ? signal : "SIGKILL");
    state.stopped = signal;
  };
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"] as const;
  signals.forEach((signal) => process.on(signal, stop));
  const run = async (folder: string): Promise<void> => {
    // Signals that came while files were read or written arrive now.
    await setImmediate();
    assert.ok(state.stopped === null, `stopped by ${state.stopped}`);
    // The output goes to stderr, because stdout is for the report.
    const child = spawn(program, rest, { cwd: folder, stdio: ["ignore", process.stderr.fd, "inherit"] });
    state.child = child;
    const { code, signal, error } = await new Promise<Ending>((resolve) => {
      child.once("error", ({ message }) => child.pid === undefined && resolve({ code: null, signal: null, error: message }));
      child.once("close", (code, signal) => resolve({ code, signal }));
    });
    state.child = null;
    assert.ok(state.stopped === null, `stopped by ${state.stopped}`);
    assert.ok(error === undefined, `the lock command did not start: ${error}`);
    assert.ok(code === 0, `lock command failed with ${signal ?? `exit code ${code}`} in ${folder}`);
    assert.ok(isFile(join(folder, LOCK)), `lock command succeeded but did not create ${join(folder, LOCK)}`);
  };
  return { run, close: () => signals.forEach((signal) => process.off(signal, stop)) };
};

const isFile = (path: string): boolean => lstatSync(path, { throwIfNoEntry: false })?.isFile() ?? false;

const sortKeys = (_key: string, value: unknown): unknown =>
  typeof value === "object" && value !== null && !Array.isArray(value)
    ? Object.fromEntries(Object.entries(value).toSorted(([left], [right]) => order(left, right)))
    : value;

const report = (output: string | undefined, { packages, findings }: Cohort, fix?: Readonly<Record<string, unknown>>): void => {
  const content = { schema: "zed.role-contract-audit/v1", packages, findings, ok: findings.length === 0, ...(fix ? { fix } : {}) };
  const text = JSON.stringify(content, sortKeys, 2);
  if (output === undefined) printLine(text);
  else writeFileSync(output, `${text}\n`);
};

type Saved = Readonly<{ path: string; content: Uint8Array; mode: number }> | Readonly<{ path: string; content: null }>;

const save = (path: string): Saved => {
  const found = lstatSync(path, { throwIfNoEntry: false });
  if (!found) return { path, content: null };
  assert.ok(found.isFile(), `${path} is not an ordinary file, so it could not be put back after a failure`);
  return { path, content: readFileSync(path), mode: found.mode };
};

const restore = ({ path, ...saved }: Saved): void => {
  const now = lstatSync(path, { throwIfNoEntry: false });
  if (saved.content === null) return rmSync(path, { recursive: true, force: true });
  if (now?.isFile() && now.mode === saved.mode && readFileSync(path).equals(saved.content)) return;
  // The lock command may have made a folder or a link where there was a file.
  if (!now?.isFile()) rmSync(path, { recursive: true, force: true });
  replaceFile(path, saved.content, saved.mode);
};

type Applied = Readonly<{ error: string | null; notRestored: readonly string[] }>;

const requireClean = (roots: readonly string[], changed: readonly string[]): void => {
  const { packages, findings } = loadCohort(roots);
  const found = new Set(packages.map(({ manifest }) => manifest));
  const missing = changed.filter((manifest) => !found.has(manifest));
  assert.ok(missing.length === 0, `the lock command removed or broke ${missing.join(", ")}`);
  const messages = findings.map(({ code, message }) => `${code}: ${message}`).join("; ");
  assert.ok(messages === "", `post-fix role graph is not clean: ${messages}`);
};

/** Write the new manifests and refresh the locks. On any failure put every file back that can be. */
const apply = async (options: Options, patched: ReadonlyMap<string, string>, saved: readonly Saved[]): Promise<Applied> => {
  const lock = lockRunner(options.lockCommand);
  const manifests = [...patched.keys()];
  try {
    patched.forEach((text, manifest) => replaceFile(manifest, text, statSync(manifest).mode));
    await manifests.reduce((done, manifest) => done.then(() => lock.run(dirname(manifest))), Promise.resolve());
    requireClean(options.roots, manifests);
    return { error: null, notRestored: [] };
  } catch (error) {
    const notRestored = saved.flatMap((item) => {
      const restored = attempt(() => restore(item));
      return restored.ok ? [] : [`${item.path}: ${restored.error}`];
    });
    return { error: error instanceof Error ? error.message : String(error), notRestored };
  } finally {
    lock.close();
  }
};

/** The text of a manifest with the new versions. An error names the file. */
const patch = (manifest: string, changes: readonly Change[]): string => {
  const updates = new Map(changes.map(({ dependency, expected }) => [dependency, expected]));
  const result = attempt(() => setDependencies(readText(manifest), updates));
  return result.ok ? result.value : assert.fail(`${manifest}: ${result.error}`);
};

const fix = async (options: Options): Promise<number> => {
  const { output, dryRun, lockCommand } = options;
  splitCommand(lockCommand);
  // A report that cannot be written has to fail before anything changes.
  const reserved = output !== undefined && [MANIFEST, LOCK].includes(basename(output));
  assert.ok(!reserved, "--output must not be a manifest or a lock");
  if (output !== undefined) closeSync(openSync(output, "a"));
  const cohort = loadCohort(options.roots);
  const unchanged = { dry_run: dryRun, changed_manifests: [], lock_commands: [] };
  if (cohort.findings.some(({ code }) => !EDITABLE.has(code))) {
    const message = "non-editable findings must be resolved before fix can mutate files";
    report(output, cohort, { status: "blocked", ...unchanged, message });
    return 2;
  }
  const changes = planChanges(cohort);
  if (changes.length === 0) {
    report(output, cohort, { status: "clean", ...unchanged });
    return 0;
  }
  const updates = Map.groupBy(changes, ({ manifest }) => manifest);
  const patched = new Map([...updates].map(([manifest, items]) => [manifest, patch(manifest, items)]));
  const details = {
    dry_run: dryRun,
    planned_changes: changes,
    changed_manifests: [...patched.keys()],
    lock_commands: [...patched.keys()].map((manifest) => ({ cwd: dirname(manifest), command: lockCommand })),
  };
  const saved = [...patched.keys()].flatMap((manifest) => [manifest, join(dirname(manifest), LOCK)]).map(save);
  if (dryRun) {
    report(output, cohort, { status: "planned", ...details });
    return 0;
  }
  const { error, notRestored } = await apply(options, patched, saved);
  if (error === null) {
    report(output, loadCohort(options.roots), { status: "applied", ...details });
    return 0;
  }
  notRestored.forEach((message) => printErrorLine(`not put back: ${message}`));
  const status = notRestored.length === 0 ? "rolled-back" : "rollback-failed";
  const after = attempt(() => loadCohort(options.roots));
  report(output, after.ok ? after.value : cohort, { status, ...details, error, not_restored: notRestored });
  return 2;
};

const main = async (): Promise<number> => {
  const { values, positionals } = parseArgs({
    args: argv.slice(2),
    allowPositionals: true,
    options: {
      output: { type: "string" },
      "lock-command": { type: "string", default: "zed install" },
      "dry-run": { type: "boolean", default: false },
    },
  });
  const [mode, ...roots] = positionals;
  assert.ok(mode === "audit" || mode === "check" || mode === "fix", USAGE);
  assert.ok(roots.length > 0, USAGE);
  const options = { roots, output: values.output, lockCommand: values["lock-command"], dryRun: values["dry-run"] };
  if (mode === "fix") return fix(options);
  assert.ok(!options.dryRun, "--dry-run is only valid with fix");
  const cohort = loadCohort(roots);
  report(options.output, cohort);
  return mode === "audit" || cohort.findings.length === 0 ? 0 : 2;
};

process.exitCode = await main().catch((error: unknown) => {
  printErrorLine(error instanceof Error ? error.message : String(error));
  return 2;
});
