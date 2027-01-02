/** Run with node scripts/check-npm-ci.ts target/debug/zed-npm-ci. */
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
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
  "duplicate",
  "tamper",
  "missing",
  "transitive",
] as const;

type Scenario = (typeof SCENARIOS)[number];

const DAMAGED = "@demo/b";

/** The entry that makes the damaged package's archive unacceptable. */
const HOSTILE_ENTRIES: Readonly<Partial<Record<Scenario, TarEntry>>> = {
  escape: { kind: "file", path: "package/../escape", contents: "" },
  link: { kind: "symlink", path: "package/link", target: "/tmp" },
  duplicate: { kind: "file", path: "package/index.js", contents: "" },
};

const packageArchive = (name: string, damage: Scenario | null): Buffer => {
  const hostile = damage === null ? undefined : HOSTILE_ENTRIES[damage];
  const manifest = {
    name: damage === "identity" ? "wrong" : name,
    version: "1.0.0",
    scripts: { postinstall: "/usr/bin/touch BAD" },
    ...(damage === "transitive" && { dependencies: { extra: "1.0.0" } }),
  };
  return tarGz([
    { kind: "file", path: "package/package.json", contents: JSON.stringify(manifest) },
    { kind: "file", path: "package/index.js", contents: "module.exports = 42" },
    ...(hostile ? [hostile] : []),
  ]);
};

/** Put the package in the cache, damaged as the scenario asks, and return its lock entry. */
const publish = (cache: string, name: string, scenario: Scenario): Readonly<Record<string, string>> => {
  const damage = name === DAMAGED ? scenario : null;
  const blob = packageArchive(name, damage);
  const digest = createHash("sha512").update(blob).digest();
  if (damage !== "missing") {
    writeFileSync(
      join(cache, `${digest.toString("hex")}.tgz`),
      damage === "tamper" ? Buffer.concat([blob, Buffer.from("x")]) : blob,
    );
  }
  return {
    version: "1.0.0",
    integrity: `sha512-${digest.toString("base64")}`,
    resolved: `https://registry.npmjs.org/${name}/-/${basename(name)}-1.0.0.tgz`,
    ...(scenario === "lock-name" && name === DAMAGED && { name: "other" }),
  };
};

const check = (binary: string, environment: Environment, scenario: Scenario): Promise<void> =>
  withTemporaryDirectory(async (root) => {
    const cache = join(root, ".zed/npm");
    mkdirSync(cache, { recursive: true });
    const names = ["a", DAMAGED];
    const dependencies = Object.fromEntries(names.map((name) => [name, "1.0.0"]));
    const packages = {
      "": { dependencies },
      ...Object.fromEntries(names.map((name) => [`node_modules/${name}`, publish(cache, name, scenario)])),
    };
    const files = [join(root, "package.json"), join(root, "package-lock.json")] as const;
    const wanted = scenario === "drift" ? { ...dependencies, a: "2.0.0" } : dependencies;
    writeFileSync(files[0], JSON.stringify({ dependencies: wanted }));
    writeFileSync(files[1], JSON.stringify({ lockfileVersion: 3, packages }));
    const snapshot = files.map((file) => readFileSync(file, "utf8"));
    const install = () =>
      run(binary, [], { cwd: root, env: { ...environment, ZED_NPM_OFFLINE: "1", PATH: "" }, timeoutMs: 15_000 });

    const result = await install();
    if (scenario === "valid") {
      assert.equal(result.status, 0, `${scenario}: ${result.stderr}`);
      await runNode("if(require('a')!==42 || require('@demo/b')!==42) process.exit(1)", {
        cwd: root,
        env: environment,
        timeoutMs: 15_000,
      });
      assert.notEqual((await install()).status, 0, "replaced existing installation");
    } else {
      assert.ok(result.status === 1 && !existsSync(join(root, "node_modules")), `${scenario}: ${result.stderr}`);
    }
    const scriptsRan = readdirSync(root, { recursive: true, encoding: "utf8" }).some((path) => basename(path) === "BAD");
    assert.deepEqual(files.map((file) => readFileSync(file, "utf8")), snapshot, "unexpected side effect");
    assert.ok(!scriptsRan && entriesWithPrefix(root, ".zed-npm-").length === 0, "unexpected side effect");
    printLine(`PASS ${scenario}`);
  });

const binary = binaryArgument(argv, "node scripts/check-npm-ci.ts target/debug/zed-npm-ci");
for (const scenario of SCENARIOS) await check(binary, env, scenario);
