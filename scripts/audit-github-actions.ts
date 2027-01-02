#!/usr/bin/env node
/**
 * Fail closed on new or modified GitHub Actions workflow risk.
 *
 * Legacy workflows are admitted only when their exact Git blob SHA matches the
 * reviewed baseline. Any new or changed workflow must satisfy the hardened policy.
 * Narrow job-level write grants require an explicit, path-and-job-specific policy
 * entry; top-level write grants are always rejected. Permission mappings must use
 * canonical, unquoted block syntax so alternate YAML spellings cannot bypass the
 * text-level policy audit.
 */
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const FULL_SHA = /^[0-9a-f]{40}$/;
const DIGEST = /^sha256:[0-9a-f]{64}$/;
const JOB = /^  ([A-Za-z0-9_-]+):(?:\s*#.*)?$/;
const USES = /\buses:\s*([^\s#]+)/;
const TOP_LEVEL_PERMISSION = /^  ([A-Za-z0-9_-]+):\s*(read|write|none)\s*(?:#.*)?$/;
const JOB_PERMISSION = /^      ([A-Za-z0-9_-]+):\s*(read|write|none)\s*(?:#.*)?$/;
/** Characters that parsers treat differently: as a space, a line break or an error. */
const AMBIGUOUS = /[\x00-\x08\v\f\x0e-\x1f\x7f-\x9f\ufeff]/;
const LINE_BREAK = /\r\n|[\n\r\v\f\x1c-\x1e\x85\u2028\u2029]/;

/** Approved write permissions of each job. */
export type JobWrites = ReadonlyMap<string, ReadonlySet<string>>;

type Job = { readonly name: string; readonly lines: readonly string[] };
type Policy = { readonly baseline: ReadonlyMap<string, string>; readonly allowed: ReadonlyMap<string, JobWrites> };
type Result<T> = { readonly ok: true; readonly value: T } | { readonly ok: false; readonly error: string };
type Audit = { readonly accepted: readonly string[]; readonly findings: readonly string[] };

const isBlank = (line: string): boolean => line.trim() === "";
const isComment = (line: string): boolean => line.trimStart().startsWith("#");
const isTopLevel = (line: string): boolean => !isBlank(line) && !/^[ \t]/.test(line);
const indentation = (line: string): number => line.length - line.replace(/^ +/, "").length;
const splitLines = (text: string): readonly string[] => text.split(LINE_BREAK);
const duplicates = (names: readonly string[]): readonly string[] =>
  names.filter((name, index) => names.indexOf(name) !== index);

/** The lines up to the first one that ends the block. */
const until = (lines: readonly string[], ends: (line: string) => boolean): readonly string[] => {
  const end = lines.findIndex(ends);
  return end < 0 ? lines : lines.slice(0, end);
};

/** The identity that Git gives to a file with this content. */
export const gitBlobSha = (data: Uint8Array): string =>
  createHash("sha1").update(`blob ${data.length}\0`).update(data).digest("hex");

const topLevelSection = (lines: readonly string[], name: string): readonly string[] | undefined => {
  const start = lines.findIndex((line) => line.trimEnd() === `${name}:`);
  return start < 0 ? undefined : until(lines.slice(start + 1), isTopLevel);
};

const workflowJobs = (lines: readonly string[]): readonly Job[] => {
  const section = topLevelSection(lines, "jobs") ?? [];
  const starts = section.flatMap((line, index) => {
    const name = JOB.exec(line.trimEnd())?.[1];
    return name === undefined ? [] : [{ name, index }];
  });
  return starts.map(({ name, index }, position) => ({
    name,
    lines: section.slice(index + 1, starts[position + 1]?.index),
  }));
};

const auditTopLevelPermissions = (path: string, lines: readonly string[]): readonly string[] => {
  const section = topLevelSection(lines, "permissions");
  if (section === undefined) {
    return lines.some((line) => /^permissions:\s*\S/.test(line))
      ? [
          `${path}: top-level permissions must use a canonical block mapping; ` +
            "inline maps, aliases, quoted values, and read-all/write-all are prohibited",
        ]
      : [`${path}: top-level permissions block is required`];
  }
  const entries = section
    .filter((line) => !isBlank(line) && !isComment(line))
    .map((line) => TOP_LEVEL_PERMISSION.exec(line));
  const granted = entries.flatMap((entry) => (entry ? [{ scope: entry[1] ?? "", access: entry[2] ?? "" }] : []));
  return [
    ...entries
      .filter((entry) => entry === null)
      .map(
        () =>
          `${path}: top-level permissions must use unquoted 'scope: read|none' entries; ` +
          "inline maps, aliases, quoted values, and read-all/write-all are prohibited",
      ),
    ...duplicates(granted.map(({ scope }) => scope)).map(
      (scope) => `${path}: duplicate top-level permission entry: ${scope}`,
    ),
    ...granted
      .filter(({ access }) => access === "write")
      .map(() => `${path}: top-level write permissions are prohibited`),
    ...(granted.findLast(({ scope }) => scope === "contents")?.access === "read"
      ? []
      : [`${path}: permissions must include contents: read`]),
  ];
};

const auditJobPermissions = (
  path: string,
  job: Job,
): { readonly writes: readonly string[]; readonly findings: readonly string[] } => {
  const where = `${path}: job '${job.name}'`;
  const blocks = job.lines.flatMap((line, index) => (line.startsWith("    permissions:") ? [index] : []));
  const audits = blocks.map((start) => {
    if (job.lines[start]?.trimEnd() !== "    permissions:") {
      return {
        writes: [],
        findings: [
          `${where} permissions must use a canonical block mapping; ` +
            "inline maps, aliases, quoted values, and read-all/write-all are prohibited",
        ],
      };
    }
    const entries = until(job.lines.slice(start + 1), (line) => !isBlank(line) && indentation(line) <= 4)
      .filter((line) => !isBlank(line) && !isComment(line))
      .map((line) => JOB_PERMISSION.exec(line));
    const granted = entries.flatMap((entry) => (entry ? [{ scope: entry[1] ?? "", access: entry[2] ?? "" }] : []));
    return {
      writes: granted.filter(({ access }) => access === "write").map(({ scope }) => scope),
      findings: [
        ...entries
          .filter((entry) => entry === null)
          .map(() => `${where} permissions must use unquoted 'scope: read|write|none' entries`),
        ...duplicates(granted.map(({ scope }) => scope)).map(
          (scope) => `${where} has duplicate permission entry: ${scope}`,
        ),
      ],
    };
  });
  return {
    writes: [...new Set(audits.flatMap(({ writes }) => writes))].toSorted(),
    findings: [
      ...audits.flatMap(({ findings }) => findings),
      ...(blocks.length > 1 ? [`${where} declares multiple permissions blocks`] : []),
    ],
  };
};

const auditJob = (path: string, job: Job, approved: ReadonlySet<string>): readonly string[] => {
  const where = `${path}: job '${job.name}'`;
  const reusable = job.lines.some((line) => /^    uses:\s*\S+/.test(line));
  const timeout = job.lines.some((line) => /^    timeout-minutes:\s*[1-9][0-9]*\s*(?:#.*)?$/.test(line));
  const { writes, findings } = auditJobPermissions(path, job);
  return [
    ...(reusable || timeout ? [] : [`${where} must set timeout-minutes`]),
    ...findings,
    ...writes.filter((scope) => !approved.has(scope)).map((scope) => `${where} has unapproved ${scope}: write permission`),
  ];
};

/** Approvals that no job uses any more. */
const staleApprovals = (path: string, jobs: readonly Job[], allowed: JobWrites): readonly string[] =>
  [...allowed.keys()].toSorted().flatMap((name) => {
    const used = new Set(
      jobs.filter((job) => job.name === name).flatMap((job) => auditJobPermissions(path, job).writes),
    );
    return [...(allowed.get(name) ?? [])]
      .filter((scope) => !used.has(scope))
      .toSorted()
      .map((scope) => `${path}: stale privilege allowance for job '${name}': ${scope}: write`);
  });

const actionReferenceFinding = (path: string, reference: string): string | undefined => {
  if (reference.startsWith("./")) return undefined;
  const ref = reference.includes("@") ? reference.slice(reference.lastIndexOf("@") + 1) : undefined;
  if (reference.startsWith("docker://")) {
    return ref !== undefined && DIGEST.test(ref)
      ? undefined
      : `${path}: docker action must be pinned by sha256 digest: ${reference}`;
  }
  if (ref === undefined) return `${path}: action is missing an immutable ref: ${reference}`;
  return FULL_SHA.test(ref) ? undefined : `${path}: action must use a full 40-character commit SHA: ${reference}`;
};

const auditActionReferences = (path: string, lines: readonly string[]): readonly string[] =>
  lines.flatMap((line, index) => {
    const reference = isComment(line) ? undefined : USES.exec(line)?.[1];
    const finding = reference === undefined ? undefined : actionReferenceFinding(path, reference);
    return finding === undefined ? [] : [`${finding} (line ${index + 1})`];
  });

const auditCheckoutCredentials = (path: string, lines: readonly string[]): readonly string[] =>
  lines.flatMap((line, index) => {
    if (!USES.exec(line)?.[1]?.startsWith("actions/checkout@")) return [];
    const own = indentation(line);
    const step = until(lines.slice(index + 1), (candidate) => {
      const other = indentation(candidate);
      return !isBlank(candidate) && (other < own || (other === own && candidate.trimStart().startsWith("- ")));
    });
    return step.some((item) => /^\s*persist-credentials:\s*false\s*(?:#.*)?$/.test(item))
      ? []
      : [`${path}:${index + 1}: actions/checkout must set persist-credentials: false`];
  });

const auditConcurrency = (path: string, lines: readonly string[]): readonly string[] => {
  const section = topLevelSection(lines, "concurrency");
  if (section === undefined) return [`${path}: top-level concurrency block is required`];
  return section.some((line) => /^  cancel-in-progress:\s*true\s*(?:#.*)?$/.test(line))
    ? []
    : [`${path}: concurrency must set cancel-in-progress: true`];
};

export const auditWorkflowText = (path: string, text: string, allowed: JobWrites = new Map()): readonly string[] => {
  const lines = splitLines(text);
  const jobs = workflowJobs(lines);
  return [
    ...(AMBIGUOUS.test(text) ? [`${path}: control characters and byte order marks are prohibited`] : []),
    ...(/^\s*pull_request_target\s*:/m.test(text) ? [`${path}: pull_request_target is prohibited`] : []),
    ...auditTopLevelPermissions(path, lines),
    ...auditConcurrency(path, lines),
    ...(jobs.length === 0 ? [`${path}: workflow must declare at least one job`] : []),
    ...jobs.flatMap((job) => auditJob(path, job, allowed.get(job.name) ?? new Set())),
    ...staleApprovals(path, jobs, allowed),
    ...auditActionReferences(path, lines),
    ...auditCheckoutCredentials(path, lines),
  ];
};

const isRecordOf = <T>(value: unknown, isItem: (item: unknown) => item is T): value is Readonly<Record<string, T>> =>
  typeof value === "object" && value !== null && !Array.isArray(value) && Object.values(value).every(isItem);
const isAny = (_item: unknown): _item is unknown => true;
const isFullSha = (item: unknown): item is string => typeof item === "string" && FULL_SHA.test(item);
const isScope = (item: unknown): item is string => typeof item === "string" && item !== "";
const isScopes = (item: unknown): item is readonly string[] =>
  Array.isArray(item) && item.length > 0 && item.every(isScope);
const isJobs = (item: unknown): item is Readonly<Record<string, readonly string[]>> => isRecordOf(item, isScopes);

const parsePolicy = (source: string): Result<Policy> => {
  const payload: unknown = JSON.parse(source);
  if (!isRecordOf(payload, isAny) || payload["version"] !== 1) {
    return { ok: false, error: "workflow security baseline version must be 1" };
  }
  const blobs = payload["legacy_workflow_blobs"];
  if (!isRecordOf(blobs, isFullSha)) {
    return { ok: false, error: "legacy_workflow_blobs must map each workflow to a full blob SHA" };
  }
  const approvals = payload["allowed_job_write_permissions"] === undefined ? {} : payload["allowed_job_write_permissions"];
  if (!isRecordOf(approvals, isJobs)) {
    return { ok: false, error: "allowed_job_write_permissions must map each workflow and job to a list of scopes" };
  }
  const jobWrites = (jobs: Readonly<Record<string, readonly string[]>>): JobWrites =>
    new Map(Object.entries(jobs).map(([job, scopes]) => [job, new Set(scopes)]));
  return {
    ok: true,
    value: {
      baseline: new Map(Object.entries(blobs)),
      allowed: new Map(Object.entries(approvals).map(([workflow, jobs]) => [workflow, jobWrites(jobs)])),
    },
  };
};

const decode = (data: Uint8Array): string => new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(data);

const auditWorkflow = (path: string, data: Uint8Array, { baseline, allowed }: Policy): Audit => {
  const blob = gitBlobSha(data);
  const reviewed = baseline.get(path);
  if (reviewed === blob) {
    return { accepted: [`legacy workflow unchanged and baseline-locked: ${path} (${blob})`], findings: [] };
  }
  const findings = auditWorkflowText(path, decode(data), allowed.get(path));
  if (findings.length === 0) return { accepted: [`hardened workflow accepted: ${path} (${blob})`], findings };
  const changed = `${path}: legacy workflow changed from reviewed blob ${reviewed} and is not fully hardened`;
  return { accepted: [], findings: reviewed === undefined ? findings : [changed, ...findings] };
};

export const auditRepository = (root: string, baselinePath: string): Result<Audit> => {
  const parsed = parsePolicy(decode(readFileSync(baselinePath)));
  if (!parsed.ok) return parsed;
  const policy = parsed.value;
  const paths = readdirSync(join(root, ".github", "workflows"))
    .filter((name) => /\.ya?ml$/.test(name))
    .toSorted()
    .map((name) => `.github/workflows/${name}`);
  const audits = paths.map((path) => auditWorkflow(path, readFileSync(join(root, path)), policy));
  const missing = (entries: ReadonlyMap<string, unknown>): readonly string[] =>
    [...entries.keys()].filter((path) => !paths.includes(path)).toSorted();
  return {
    ok: true,
    value: {
      accepted: audits.flatMap(({ accepted }) => accepted),
      findings: [
        ...audits.flatMap(({ findings }) => findings),
        ...missing(policy.baseline).map((path) => `${path}: stale baseline entry; workflow no longer exists`),
        ...missing(policy.allowed).map((path) => `${path}: stale privileged-workflow policy entry`),
      ],
    },
  };
};

type Outcome = { readonly code: number; readonly out: readonly string[]; readonly err: readonly string[] };

const failedToRun = (reason: string): Outcome => ({
  code: 2,
  out: [],
  err: [`workflow policy audit failed to run: ${reason}`],
});

const run = (): Outcome => {
  try {
    const repository = dirname(dirname(fileURLToPath(import.meta.url)));
    const { values } = parseArgs({ options: { root: { type: "string" }, baseline: { type: "string" } } });
    const audit = auditRepository(
      resolve(values.root ?? repository),
      resolve(values.baseline ?? join(repository, ".github", "workflow-security-baseline.json")),
    );
    if (!audit.ok) return failedToRun(audit.error);
    const { accepted, findings } = audit.value;
    return findings.length === 0
      ? { code: 0, out: [...accepted, "GitHub Actions policy audit passed"], err: [] }
      : { code: 1, out: accepted, err: ["GitHub Actions policy violations:", ...findings.map((text) => `- ${text}`)] };
  } catch (error) {
    return failedToRun(error instanceof Error ? error.message : String(error));
  }
};

if (process.argv[1] !== undefined && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { code, out, err } = run();
  process.stdout.write(out.map((line) => `${line}\n`).join(""));
  process.stderr.write(err.map((line) => `${line}\n`).join(""));
  process.exitCode = code;
}
