/** Run with node scripts/check-npm-ci.ts target/debug/zed-npm-ci. */
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { argv, env } from "node:process";
import {
  binaryArgument,
  entriesWithPrefix,
  type Environment,
  printLine,
  run,
  runNode,
  withTemporaryDirectory,
} from "./lib/harness.ts";
import { type TarEntry, tarGz } from "./lib/tar.ts";

const SCENARIOS = [
  "valid",
  "lock-name",
  "drift",
  "identity",
  "escape",
  "link",
  "tamper",
  "missing",
  "no-integrity",
  "platform",
  "optional",
  "foreign",
] as const;

type Scenario = (typeof SCENARIOS)[number];

type LockEntry = Readonly<{ version: string; resolved: string; integrity?: string; name?: string; os?: readonly string[] }>;

const INSTALLED: readonly Scenario[] = ["valid", "link", "optional"];
const DAMAGED = "@demo/b";
const NAMES = ["a", DAMAGED] as const;

/** Entries that must not reach the disk, or only inside the package. */
const hostileEntries = (root: string, damage: Scenario | null): readonly TarEntry[] => {
  if (damage === "escape") return [{ kind: "file", path: "package/../escape", contents: "" }];
  if (damage !== "link") return [];
  return [
    { kind: "symlink", path: "package/link", target: root },
    { kind: "file", path: "package/link/through", contents: "" },
  ];
};

const packageArchive = (root: string, name: string, damage: Scenario | null): Buffer => {
  const manifest = {
    name: damage === "identity" ? "wrong" : name,
    version: "1.0.0",
    scripts: { postinstall: "/usr/bin/touch BAD" },
    bin: { tool: "index.js", outside: "../../../escape" },
  };
  return tarGz([
    { kind: "file", path: "package/package.json", contents: JSON.stringify(manifest) },
    { kind: "file", path: "package/index.js", contents: "#!/usr/bin/env node\r\nmodule.exports = 42" },
    { kind: "file", path: "package/node_modules/planted/index.js", contents: "module.exports = 'BAD'" },
    ...hostileEntries(root, damage),
  ]);
};

/** Put the package in the cache, damaged as the scenario asks, and return its lock entry. */
const publish = (root: string, cache: string, name: string, scenario: Scenario): LockEntry => {
  const damage = name === DAMAGED ? scenario : null;
  const blob = packageArchive(root, name, damage);
  const digest = createHash("sha512").update(blob).digest();
  if (damage !== "missing") {
    writeFileSync(
      join(cache, `${digest.toString("hex")}.tgz`),
      damage === "tamper" ? Buffer.concat([blob, Buffer.from("x")]) : blob,
    );
  }
  return {
    version: "1.0.0",
    resolved: `https://registry.npmjs.org/${name}/-/${basename(name)}-1.0.0.tgz`,
    ...(damage !== "no-integrity" && { integrity: `sha512-${digest.toString("base64")}` }),
    ...(damage === "lock-name" && { name: "other" }),
    ...((damage === "platform" || damage === "optional") && { os: ["none"] }),
  };
};

/** Every path below `directory` that is not a directory. */
const filesBelow = (directory: string): readonly string[] =>
  readdirSync(directory, { recursive: true, encoding: "utf8" }).filter(
    (path) => !statSync(join(directory, path), { throwIfNoEntry: false })?.isDirectory(),
  );

const checkInstallation = async (root: string, environment: Environment, scenario: Scenario): Promise<void> => {
  const modules = join(root, "node_modules");
  const options = { cwd: root, env: environment, timeoutMs: 15_000 };
  const wanted = scenario === "optional" ? ["a"] : NAMES;
  for (const name of wanted) await runNode(`if(require('${name}')!==42) process.exit(1)`, options);
  const tool = await run(join(modules, ".bin/tool"), [], options);
  assert.equal(tool.status, 0, `${scenario}: .bin/tool failed: ${tool.stderr}`);
  const expected = [
    ".bin/tool",
    ".zed-npm.json",
    ...wanted.flatMap((name) => [`${name}/index.js`, `${name}/package.json`]),
    ...(scenario === "link" ? [`${DAMAGED}/link/through`] : []),
  ];
  assert.deepEqual(filesBelow(modules).toSorted(), expected.toSorted(), "unexpected files");
};

const check = (binary: string, environment: Environment, scenario: Scenario): Promise<void> =>
  withTemporaryDirectory(async (root) => {
    const cache = join(root, ".zed/npm");
    const modules = join(root, "node_modules");
    mkdirSync(cache, { recursive: true });
    const project =
      scenario === "optional"
        ? { dependencies: { a: "1.0.0" }, optionalDependencies: { [DAMAGED]: "1.0.0" } }
        : { dependencies: { a: "1.0.0", [DAMAGED]: "1.0.0" } };
    const packages = {
      "": project,
      ...Object.fromEntries(NAMES.map((name) => [`node_modules/${name}`, publish(root, cache, name, scenario)])),
    };
    const manifest = scenario === "drift" ? { dependencies: { ...project.dependencies, a: "2.0.0" } } : project;
    const files = [join(root, "package.json"), join(root, "package-lock.json")] as const;
    writeFileSync(files[0], JSON.stringify(manifest));
    writeFileSync(files[1], JSON.stringify({ lockfileVersion: 3, packages }));
    if (scenario === "foreign") mkdirSync(join(modules, "other"), { recursive: true });
    const snapshot = files.map((file) => readFileSync(file, "utf8"));
    const install = () =>
      run(binary, [], { cwd: root, env: { ...environment, ZED_NPM_OFFLINE: "1", PATH: "" }, timeoutMs: 15_000 });

    const result = await install();
    if (INSTALLED.includes(scenario)) {
      assert.equal(result.status, 0, `${scenario}: ${result.stderr}`);
      await checkInstallation(root, environment, scenario);
      const stale = join(modules, "stale");
      writeFileSync(stale, "");
      const again = await install();
      assert.ok(again.status === 0 && !existsSync(stale), `did not replace its own installation: ${again.stderr}`);
    } else if (scenario === "foreign") {
      const kept = statSync(join(modules, "other"), { throwIfNoEntry: false })?.isDirectory();
      const refused = result.status === 1 && result.stderr.includes("not made by zed or npm");
      assert.ok(kept && refused, `${scenario}: ${result.stderr}`);
    } else {
      assert.ok(result.status === 1 && !existsSync(modules), `${scenario}: ${result.stderr}`);
    }

    assert.deepEqual(files.map((file) => readFileSync(file, "utf8")), snapshot, "unexpected side effect");
    const scriptRan = readdirSync(root, { recursive: true, encoding: "utf8" }).some((path) => basename(path) === "BAD");
    const escaped = ["through", "escape"].some((name) => existsSync(join(root, name)));
    const staging = entriesWithPrefix(root, ".zed-npm-");
    assert.ok(!scriptRan && !escaped && staging.length === 0, "unexpected side effect");
    printLine(`PASS ${scenario}`);
  });

const binary = binaryArgument(argv, "node scripts/check-npm-ci.ts target/debug/zed-npm-ci");
for (const scenario of SCENARIOS) await check(binary, env, scenario);
