/** Exercise frozen lock topology without calling npm or a registry. */
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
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
import { tarGz } from "./lib/tar.ts";

type Requirements = Record<string, string | undefined>;

type Entry = {
  version: string;
  dependencies?: Requirements;
  peerDependencies?: Requirements | undefined;
  peerDependenciesMeta?: Record<string, { optional: boolean }>;
  integrity?: string;
  resolved?: string;
  dev?: boolean;
};

type Project = {
  dependencies: Requirements;
  devDependencies: Requirements;
  peerDependencies?: Requirements;
  overrides?: Requirements;
};

const TESTS = [
  "empty-overrides",
  "unrelated-override",
  "override-match",
  "override-drift",
  "peer-override-drift",
  "nested",
  "shadow",
  "orphan",
  "drift",
  "peer",
  "parent-link",
  "cache-link",
  "range",
  "invalid-path",
  "fifo",
  "overlap",
  "url",
  "peer-exact",
  "peer-tilde",
  "peer-shadow",
  "peer-version",
  "peer-unsupported",
  "peer-meta",
  "peer-transitive",
  "peer-overlap",
  "peer-drift",
  "peer-omitted",
  "peer-root",
] as const;

type Test = (typeof TESTS)[number];

/** What the refusal must say. Every other case has to install. */
const REFUSALS: Readonly<Partial<Record<Test, string>>> = {
  "empty-overrides": "the lock has b 1.0.1",
  "unrelated-override": "the lock has b 1.0.1",
  "override-drift": "the lock has shared 0.1.4",
  "peer-override-drift": "the lock has shared 0.1.4",
  shadow: "the lock has b 2.1.3",
  range: "the lock has b 2.1.3",
  "invalid-path": "invalid package name",
  url: "only from registry.npmjs.org",
  fifo: "not a regular file",
  "parent-link": "cache directory",
  "cache-link": "cache file",
};

const TOOL_PEER: Readonly<Partial<Record<Test, string>>> = { "peer-exact": "2.1.3", "peer-tilde": "~2.1.0" };

const exercise = (binary: string, environment: Environment, test: Test): Promise<void> =>
  withTemporaryDirectory(async (root) => {
    const cache = join(root, ".zed/npm");
    const outside = join(root, "outside");
    const modules = join(root, "node_modules");
    mkdirSync(cache, { recursive: true });
    const project: Project = {
      dependencies: { "@org/a": "^1.1.0", b: "~2.1.0" },
      devDependencies: { tool: "1.0.0" },
    };
    const packages: Record<string, Entry | Project> = { "": project };

    /** Publish one package to the cache and lock it. Later edits to the entry make the lock drift. */
    const add = (
      slot: string,
      version: string,
      code: string,
      dependencies?: Requirements,
      peerDependencies?: Requirements,
    ): Entry => {
      const name = slot.split("/node_modules/").at(-1) ?? slot;
      const manifest = {
        version,
        ...(dependencies && { dependencies: { ...dependencies } }),
        ...(peerDependencies && { peerDependencies: { ...peerDependencies } }),
      };
      const data = tarGz([
        { kind: "file", path: "package/package.json", contents: JSON.stringify({ ...manifest, name }) },
        { kind: "file", path: "package/index.js", contents: code },
      ]);
      const digest = createHash("sha512").update(data).digest();
      const artifact = join(cache, `${digest.toString("hex")}.tgz`);
      writeFileSync(artifact, data);
      if (test === "cache-link" && slot === "b") {
        renameSync(artifact, outside);
        symlinkSync(outside, artifact);
      }
      const entry: Entry = {
        ...manifest,
        integrity: `sha512-${digest.toString("base64")}`,
        resolved: `https://registry.npmjs.org/${name}/-/${name.split("/").at(-1)}-${version}.tgz`,
      };
      packages[`node_modules/${slot}`] = entry;
      return entry;
    };

    const a = add("@org/a", "1.2.0", "module.exports=require('b')+require('shared')", {
      b: "^1.0.0",
      shared: "~0.1.0",
    });
    const b = add("b", "2.1.3", "module.exports=2");
    add("shared", "0.1.4", "module.exports=41", { "@org/a": "^1.0.0" });
    const toolPeers: Requirements = { b: TOOL_PEER[test] ?? "^2.0.0" };
    const tool = add("tool", "1.0.0", "module.exports=require('b')+1", { shared: "^0.1.0" }, toolPeers);
    tool.dev = true;
    if (test !== "shadow") add("@org/a/node_modules/b", "1.0.1", "module.exports=1");

    const override = (overrides: Requirements, dependencies: Requirements): void => {
      project.overrides = overrides;
      a.dependencies = { ...a.dependencies, ...dependencies };
    };
    const arrange: Readonly<Partial<Record<Test, () => void>>> = {
      "peer-shadow": () => add("tool/node_modules/b", "2.1.3", "module.exports=99"),
      "peer-version": () => (tool.peerDependencies = { b: "^1.0.0" }),
      "peer-unsupported": () => (tool.peerDependencies = { b: ">=2" }),
      "peer-meta": () => (tool.peerDependenciesMeta = { b: { optional: true } }),
      "peer-transitive": () => {
        a.peerDependencies = { tool: "1.0.0" };
        project.devDependencies = {};
        b.dependencies = { tool: "1.0.0" };
      },
      "peer-overlap": () => (tool.peerDependencies = { ...toolPeers, shared: "0.1.4" }),
      "peer-drift": () => (tool.peerDependencies = { b: "2.1.3" }),
      "peer-omitted": () => (tool.peerDependencies = undefined),
      "peer-root": () => (project.peerDependencies = { b: "2.1.3" }),
      orphan: () => add("unused", "1.0.0", ""),
      drift: () => (a.dependencies = { ...a.dependencies, b: "~1.0.0" }),
      peer: () => (a.peerDependencies = { other: "1.0.0" }),
      "parent-link": () => {
        renameSync(cache, outside);
        symlinkSync(outside, cache);
      },
      "empty-overrides": () => override({}, { b: "^2.0.0" }),
      "unrelated-override": () => override({ shared: "0.1.4" }, { b: "^2.0.0" }),
      "override-match": () => override({ shared: "0.1.4" }, { shared: "^1.0.0" }),
      "override-drift": () => override({ shared: "0.2.0" }, { shared: "^1.0.0" }),
      "peer-override-drift": () => {
        override({ shared: "0.2.0" }, { shared: undefined });
        tool.dependencies = {};
        tool.peerDependencies = { ...toolPeers, shared: "0.1.4" };
      },
      range: () => (project.dependencies["b"] = "~2.0.0"),
      "invalid-path": () => (project.dependencies["../outside"] = "1.0.0"),
      overlap: () => (project.devDependencies["b"] = "2.1.3"),
      url: () => {
        tool.resolved = "https://example.invalid/bad";
        renameSync(cache, join(root, "absent"));
      },
    };
    arrange[test]?.();

    writeFileSync(join(root, "package.json"), JSON.stringify(project));
    writeFileSync(join(root, "package-lock.json"), JSON.stringify({ lockfileVersion: 3, packages }));
    if (test === "fifo") {
      rmSync(join(root, "package.json"));
      const made = await run("mkfifo", [join(root, "package.json")], { cwd: root, env: environment, timeoutMs: 15_000 });
      assert.equal(made.status, 0, made.stderr);
    }

    const result = await run(binary, [], {
      cwd: root,
      env: { ...environment, PATH: "", ZED_NPM_OFFLINE: "1" },
      timeoutMs: 15_000,
    });
    const refusal = REFUSALS[test];
    if (refusal === undefined) {
      assert.equal(result.status, 0, `${test}: ${result.stderr}`);
      await runNode("if(require('@org/a')!==42 || require('b')!==2 || require('tool')!==3) process.exit(1)", {
        cwd: root,
        env: environment,
        timeoutMs: 15_000,
      });
      const unneeded = ["unused", "tool/node_modules"].filter((name) => existsSync(join(modules, name)));
      assert.deepEqual(unneeded, [], `${test}: installed a package that nothing needs`);
    } else {
      assert.ok(result.status === 1 && !existsSync(modules), `${test}: ${result.stderr}`);
      assert.ok(result.stderr.includes(refusal), `${test}: ${result.stderr}`);
    }
    assert.deepEqual(entriesWithPrefix(root, ".zed-npm-"), [], "staging leak");
    printLine(`PASS ${test}`);
  });

const binary = binaryArgument(argv, "node scripts/check-npm-graph.ts target/debug/zed-npm-ci");
for (const test of TESTS) await exercise(binary, env, test);
