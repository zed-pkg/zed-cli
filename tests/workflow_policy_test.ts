// Run with node --test tests/workflow_policy_test.ts
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { auditRepository, auditWorkflowText, gitBlobSha, type JobWrites } from "../scripts/audit-github-actions.ts";

const PINNED_CHECKOUT = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1";
const PINNED_REUSABLE =
  "zed-pkg/zed-monorepo/.github/workflows/agents-policy-reusable.yml@fb2417b1a976459e3de740f788916d3d91d3669e";

const workflow = (on: string, jobs: string): string => `name: policy fixture

on:
${on}

permissions:
  contents: read

concurrency:
  group: policy-\${{ github.ref }}
  cancel-in-progress: true

jobs:
${jobs}`;

const job = (name: string, rest: string): string => `  ${name}:
    runs-on: ubuntu-latest
    timeout-minutes: 10
${rest}`;

const CHECKOUT = `    steps:
      - uses: ${PINNED_CHECKOUT}
        with:
          persist-credentials: false
`;
const GOOD = workflow("  pull_request:", job("test", `${CHECKOUT}      - name: Test\n        run: node --version\n`));
const RELEASE = workflow(
  '  push:\n    tags: ["v*"]',
  job("build", CHECKOUT) + job("release", "    permissions:\n      contents: write\n    steps:\n      - run: echo release\n"),
);
const RELEASE_APPROVAL: JobWrites = new Map([["release", new Set(["contents"])]]);

/** The fixture with one change, which has to apply. */
const changed = (text: string, from: string, to: string): string => {
  assert.ok(text.includes(from), `fixture lacks ${from}`);
  return text.replace(from, () => to);
};

const refused = (text: string, reason: string, allowed?: JobWrites): void => {
  const findings = auditWorkflowText("fixture.yml", text, allowed);
  assert.ok(
    findings.some((finding) => finding.includes(reason)),
    `no "${reason}" in ${JSON.stringify(findings)}`,
  );
};

test("a hardened workflow passes", () => {
  assert.deepEqual(auditWorkflowText("good.yml", GOOD), []);
});

test("a reusable workflow job needs no timeout", () => {
  const text = workflow("  pull_request:", `  validate:\n    uses: ${PINNED_REUSABLE}\n`);
  assert.deepEqual(auditWorkflowText("reusable.yml", text), []);
});

test("a job write permission needs its exact approval", () => {
  refused(RELEASE, "unapproved contents: write");
  assert.deepEqual(auditWorkflowText("release.yml", RELEASE, RELEASE_APPROVAL), []);
  refused(GOOD, "stale privilege allowance", RELEASE_APPROVAL);
});

const TOP = "permissions:\n  contents: read";
const WRITE = "    permissions:\n      contents: write";
const CASES: readonly (readonly [name: string, text: string, reason: string])[] = [
  ["a mutable action", changed(GOOD, PINNED_CHECKOUT, "actions/checkout@v4"), "full 40-character commit SHA"],
  ["an action without a ref", changed(GOOD, PINNED_CHECKOUT, "actions/checkout"), "missing an immutable ref"],
  ["a mutable docker action", `${GOOD}      - uses: docker://example.invalid/tool:latest\n`, "sha256 digest"],
  ["checkout credentials", changed(GOOD, "persist-credentials: false", "fetch-depth: 1"), "persist-credentials: false"],
  ["a top-level write", changed(GOOD, "contents: read", "contents: write"), "top-level write permissions"],
  ["no top-level permissions", changed(GOOD, `${TOP}\n`, ""), "permissions block is required"],
  ["a top-level inline map", changed(GOOD, TOP, "permissions: {contents: write}"), "canonical block mapping"],
  ["a quoted top-level write", changed(GOOD, "contents: read", 'contents: "write"'), "unquoted"],
  ["a repeated top-level entry", changed(GOOD, TOP, `${TOP}\n  contents: read`), "duplicate top-level permission"],
  ["write-all in a job", changed(RELEASE, WRITE, "    permissions: write-all"), "canonical block mapping"],
  ["an inline map in a job", changed(RELEASE, WRITE, "    permissions: {contents: write}"), "canonical block mapping"],
  ["an alias in a job", changed(RELEASE, WRITE, "    permissions: *release"), "canonical block mapping"],
  ["a quoted write in a job", changed(RELEASE, WRITE, '    permissions:\n      contents: "write"'), "unquoted"],
  ["a repeated entry in a job", changed(RELEASE, WRITE, `${WRITE}\n      contents: read`), "duplicate permission entry"],
  ["two blocks in a job", changed(RELEASE, WRITE, `${WRITE}\n${WRITE}`), "multiple permissions blocks"],
  ["pull_request_target", changed(GOOD, "pull_request:", "pull_request_target:"), "pull_request_target is prohibited"],
  ["a job without a timeout", changed(GOOD, "    timeout-minutes: 10\n", ""), "must set timeout-minutes"],
  ["a run that is not cancelled", changed(GOOD, "progress: true", "progress: false"), "cancel-in-progress: true"],
  ["no jobs", GOOD.slice(0, GOOD.indexOf("jobs:")), "at least one job"],
  ["a byte order mark", `\ufeff${GOOD}`, "byte order marks"],
  ["a control character", changed(GOOD, "jobs:", "jobs:\x1f"), "control characters"],
];
CASES.forEach(([name, text, reason]) => test(`${name} is refused`, () => refused(text, reason)));

test("an exact legacy blob is accepted, a changed one is audited", (t) => {
  const root = mkdtempSync(join(tmpdir(), "workflow-policy-"));
  t.after(() => rmSync(root, { recursive: true }));
  mkdirSync(join(root, ".github", "workflows"), { recursive: true });
  const legacy = join(root, ".github", "workflows", "legacy.yml");
  const baseline = join(root, ".github", "workflow-security-baseline.json");
  writeFileSync(legacy, "name: legacy\non: [push]\njobs: {}\n");
  const blobs = { ".github/workflows/legacy.yml": gitBlobSha(readFileSync(legacy)) };
  writeFileSync(baseline, JSON.stringify({ version: 1, legacy_workflow_blobs: blobs }));
  const findings = (): readonly string[] => {
    const audit = auditRepository(root, baseline);
    return audit.ok ? audit.value.findings : assert.fail(audit.error);
  };
  assert.deepEqual(findings(), []);

  writeFileSync(legacy, "name: changed\non: [push]\njobs: {}\n");
  assert.ok(findings()[0]?.includes("legacy workflow changed"));

  rmSync(legacy);
  assert.deepEqual(findings(), [
    ".github/workflows/legacy.yml: stale baseline entry; workflow no longer exists",
  ]);
});

test("an invalid baseline is an error", (t) => {
  const root = mkdtempSync(join(tmpdir(), "workflow-policy-"));
  t.after(() => rmSync(root, { recursive: true }));
  const baseline = join(root, "baseline.json");
  const invalid = [
    [],
    { version: 2, legacy_workflow_blobs: {} },
    { version: 1 },
    { version: 1, legacy_workflow_blobs: { "a.yml": "main" } },
    { version: 1, legacy_workflow_blobs: {}, allowed_job_write_permissions: null },
    { version: 1, legacy_workflow_blobs: {}, allowed_job_write_permissions: { "a.yml": { release: [] } } },
    { version: 1, legacy_workflow_blobs: {}, allowed_job_write_permissions: { "a.yml": { release: [1] } } },
  ];
  invalid.forEach((policy) => {
    writeFileSync(baseline, JSON.stringify(policy));
    assert.equal(auditRepository(root, baseline).ok, false);
  });
});
