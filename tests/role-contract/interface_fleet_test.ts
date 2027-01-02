// Run with node --test tests/role-contract/interface_fleet_test.ts
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const TOOL = fileURLToPath(new URL("../../tools/role-contract/github-interface-fleet.ts", import.meta.url));

type Files = Readonly<Record<string, string>>;
type Result = Readonly<{ status: number | null; stderr: string; report: Report | null }>;
type Server = Readonly<{ repository: string | null; findings: readonly string[] }>;
type Family = Readonly<{ producer_findings: readonly string[]; web: Server; api: Server }>;
type Report = Readonly<{ schema_version: number; family_count: number; conformant_count: number; families: readonly Family[] }>;

const run = (...args: readonly string[]): Result => {
  const { status, stdout, stderr } = spawnSync(process.execPath, [TOOL, ...args], { encoding: "utf8" });
  return { status, stderr, report: stdout.startsWith("{") ? JSON.parse(stdout) : null };
};

const withSnapshot = (content: unknown, body: (path: string) => void): void => {
  const root = mkdtempSync(join(tmpdir(), "zed-fleet-"));
  try {
    const path = join(root, "snapshot.json");
    writeFileSync(path, JSON.stringify(content));
    body(path);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
};

const manifest = (role: string, family: string, dependency?: string): string =>
  `[package]\nrole = "${role}"\nfamily = "${family}"\n${dependency ? `[dependencies]\n"${dependency}" = "^1"\n` : ""}`;

const repository = (fullName: string, files: Files, more: object = {}): object => ({ full_name: fullName, files, ...more });

const server = (name: string, source: string, lock = true): object =>
  repository(`acme/${name}`, {
    ".zpkg.toml": manifest("server", "demo", "acme/demo-interfaces"),
    ...(lock ? { ".zpkg.lock": "" } : {}),
    "src/lib.rs": source,
  });

const PRODUCER = repository("acme/demo-interfaces", { ".zpkg.toml": manifest("interfaces", "demo") });

test("a complete family is conformant", () => {
  const snapshot = [
    server("demo-web-server.rs", "use demo_interfaces::View;"),
    server("demo-api-server", "fn take(_: demo_interfaces::Request) {}"),
    PRODUCER,
  ];
  withSnapshot(snapshot, (path) => {
    const { status, report } = run("--snapshot", path, "--strict");
    assert.equal(status, 0);
    assert.deepEqual([report?.schema_version, report?.family_count, report?.conformant_count], [1, 1, 1]);
    assert.deepEqual([report?.families[0]?.web.repository, report?.families[0]?.api.repository], ["acme/demo-web-server.rs", "acme/demo-api-server"]);
    const output = join(path, "..", "new", "report.json");
    assert.equal(run("--snapshot", path, "--output", output).status, 0);
    assert.deepEqual(JSON.parse(readFileSync(output, "utf8")), report);
  });
});

test("metadata without an import, a missing lock and a wrong producer are found", () => {
  const wrong = repository("acme/demo-interfaces", { ".zpkg.toml": manifest("clients", "other", "acme/x") });
  const snapshot = [wrong, server("demo-web-server.rs", "use my_demo_interfaces_old::X;", false)];
  withSnapshot(snapshot, (path) => {
    const { status, report } = run("--snapshot", path, "--strict");
    assert.equal(status, 1);
    assert.equal(run("--snapshot", path).status, 0);
    const family = report?.families[0];
    assert.deepEqual(family?.producer_findings, [
      "package.role must be interfaces",
      "package.family must be demo",
      "interfaces producer must not depend on family producers",
    ]);
    assert.deepEqual(family?.web.findings, ["missing resolver-created .zpkg.lock", "no source import of generated crate demo_interfaces"]);
    assert.deepEqual([family?.api.repository, family?.api.findings], [null, ["missing api server repository"]]);
  });
});

test("archived repositories and other organizations do not count", () => {
  const files = { ".zpkg.toml": manifest("interfaces", "old") };
  const snapshot = [
    repository("acme/old-interfaces", files, { archived: true }),
    PRODUCER,
    repository("other/demo-web-server.rs", {}),
    repository("acme/demo-api-server.rs", {}, { archived: true }),
  ];
  withSnapshot(snapshot, (path) => {
    const { report } = run("--snapshot", path);
    assert.deepEqual([report?.family_count, report?.families[0]?.web.repository, report?.families[0]?.api.repository], [1, null, null]);
  });
});

test("unclear requests and snapshots are refused", () => {
  [[], ["--snapshot", "a", "--org", "b"], ["--snapshot", "/no/such/file"], ["--other"]].forEach((args) => assert.equal(run(...args).status, 2, args.join(" ")));
  [{}, [1], [{}], [{ full_name: "a" }], [{ full_name: "a/b", files: { x: 1 } }]].forEach((content) =>
    withSnapshot(content, (path) => {
      const result = run("--snapshot", path);
      assert.deepEqual([result.status, result.report], [2, null], JSON.stringify(content));
      assert.ok(result.stderr !== "");
    }),
  );
});
