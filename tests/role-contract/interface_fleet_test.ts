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

/** Run with answers instead of GitHub's. A number is a failure with that status. */
const runWith = (answers: Readonly<Record<string, unknown>>, ...args: readonly string[]): Result => {
  const source = `const answers = ${JSON.stringify(answers)};
    globalThis.fetch = async (url) => {
      const answer = answers[String(url).replace("https://api.github.com", "")] ?? 404;
      return typeof answer === "number" ? new Response("no", { status: answer }) : Response.json(answer);
    };`;
  const preload = `data:text/javascript,${encodeURIComponent(source)}`;
  const env = { ...process.env, GITHUB_TOKEN: "", GH_TOKEN: "" };
  const { status, stdout, stderr } = spawnSync(process.execPath, ["--import", preload, TOOL, ...args], { encoding: "utf8", env });
  return { status, stderr, report: stdout.startsWith("{") ? JSON.parse(stdout) : null };
};

test("GitHub's answers are read page by page and file by file", () => {
  const list = (page: number): string => `/orgs/acme/repos?type=all&sort=full_name&per_page=100&page=${page}`;
  const entry = (path: string, sha: string, mode = "100644"): object => ({ path, sha, mode, type: "blob" });
  const blob = (text: string): object => ({ encoding: "base64", content: Buffer.from(text).toString("base64") });
  const tree = "/repos/acme/demo-interfaces/git/trees/a%2Fb?recursive=1";
  const answers = {
    [list(1)]: Array.from({ length: 100 }, (_, index) => ({ full_name: `acme/other-${index}` })),
    [list(2)]: [{ full_name: "acme/demo-interfaces", default_branch: "a/b" }, { full_name: "acme/demo-web-server.rs" }],
    [tree]: { tree: [entry(".zpkg.toml", "1"), entry("big.bin", "9")] },
    "/repos/acme/demo-interfaces/git/blobs/1": blob(manifest("interfaces", "demo")),
    "/repos/acme/demo-web-server.rs/git/trees/main?recursive=1": {
      tree: [entry(".zpkg.toml", "2"), entry(".zpkg.lock", "3"), entry("src/lib.rs", "4"), entry("src/link.rs", "5", "120000")],
    },
    "/repos/acme/demo-web-server.rs/git/blobs/2": blob(manifest("server", "demo", "acme/demo-interfaces")),
    "/repos/acme/demo-web-server.rs/git/blobs/3": blob(""),
    "/repos/acme/demo-web-server.rs/git/blobs/4": blob("use demo_interfaces::X;"),
  };
  const { report, stderr } = runWith(answers, "--org", "acme", "--org", "acme", "--deep");
  assert.equal(report?.family_count, 1, stderr);
  assert.deepEqual([report?.families[0]?.producer_findings, report?.families[0]?.web.findings], [[], []]);
  // A file or list that is not complete is an error, not a missing file.
  [{ [tree]: { tree: [], truncated: true } }, { "/repos/acme/demo-interfaces/git/blobs/1": 403 }, { [list(2)]: 500 }].forEach((change) => {
    const failed = runWith({ ...answers, ...change }, "--org", "acme", "--deep");
    assert.deepEqual([failed.status, failed.report], [2, null]);
    assert.match(failed.stderr, /GitHub/);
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
