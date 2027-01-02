/**
 * Find the `*-interfaces` families of GitHub organizations and check their servers. Read-only.
 *   node tools/role-contract/github-interface-fleet.ts --org <name>... [--deep] | --snapshot <file>
 * A server is conformant only with zed role and family metadata, the exact interface dependency, a
 * lock made by the resolver, and a Rust import of the generated crate.
 */
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { argv, env } from "node:process";
import { parseArgs } from "node:util";
import { printErrorLine, printLine } from "../../scripts/lib/harness.ts";
import { isTable, parseToml } from "../../scripts/lib/toml.ts";
import type { TomlResult, TomlTable } from "../../scripts/lib/toml.ts";

const INTERFACES = /^(.+)-interfaces(?:\.rs)?$/;
const SERVER_SUFFIXES = { web: ["-web-server.rs", "-web-server"], api: ["-api-server.rs", "-api-server"] } as const;
const MANIFEST = ".zpkg.toml";
const LOCK = ".zpkg.lock";
const PAGE = 100;

type Kind = keyof typeof SERVER_SUFFIXES;
type Repository = Readonly<{
  org: string;
  name: string;
  full_name: string;
  default_branch: string;
  archived: boolean;
  files: Readonly<Record<string, string>>;
}>;
type Consumer = Readonly<{ repository: string | null; conformant: boolean; findings: readonly string[] }>;
type Family = Readonly<{
  org: string;
  family: string;
  interfaces: string;
  conformant: boolean;
  producer_findings: readonly string[];
  web: Consumer;
  api: Consumer;
}>;

const order = (left: string, right: string): number => (left === right ? 0 : left < right ? -1 : 1);

const isRecord = (value: unknown): value is Readonly<Record<string, unknown>> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/** A repository from a snapshot or from GitHub, which use the same names. */
const readRepository = (value: unknown): Repository => {
  assert.ok(isRecord(value), "a repository must be an object");
  const { full_name: fullName, default_branch: branch, files = {} } = value;
  assert.ok(typeof fullName === "string", "a repository must have a full_name");
  assert.match(fullName, /^[^/]+\/[^/]+$/, "a full_name must be owner/name");
  assert.ok(isRecord(files), `${fullName}: files must map strings to strings`);
  const texts = Object.entries(files).filter((entry): entry is [string, string] => typeof entry[1] === "string");
  assert.equal(texts.length, Object.keys(files).length, `${fullName}: files must map strings to strings`);
  const [owner = "", repository = ""] = fullName.split("/");
  return {
    org: typeof value.org === "string" && value.org !== "" ? value.org : owner,
    name: typeof value.name === "string" && value.name !== "" ? value.name : repository,
    full_name: fullName,
    default_branch: typeof branch === "string" && branch !== "" ? branch : "main",
    archived: value.archived === true,
    files: Object.fromEntries(texts),
  };
};

const githubJson = async (path: string): Promise<unknown> => {
  const token = env.GITHUB_TOKEN || env.GH_TOKEN;
  assert.ok(!token || /^[\x21-\x7e]+$/.test(token), "the GitHub token has characters that no token has");
  const response = await fetch(`https://api.github.com${path}`, {
    headers: {
      accept: "application/vnd.github+json",
      "x-github-api-version": "2022-11-28",
      "user-agent": "zed-role-contract-interface-fleet",
      ...(token ? { authorization: `Bearer ${token}` } : {}),
    },
    signal: AbortSignal.timeout(30_000),
  });
  const text = await response.text();
  assert.ok(response.ok, `GitHub API ${response.status} for ${path}: ${text.slice(0, 300)}`);
  return JSON.parse(text);
};

const listOrganization = async (org: string, page = 1): Promise<readonly Repository[]> => {
  const path = `/orgs/${encodeURIComponent(org)}/repos?type=all&sort=full_name&per_page=${PAGE}&page=${page}`;
  const items = await githubJson(path);
  assert.ok(Array.isArray(items), `unexpected GitHub repository response for ${org}`);
  const found = items.map((item: unknown) => ({ ...readRepository(item), org }));
  return items.length < PAGE ? found : [...found, ...(await listOrganization(org, page + 1))];
};

const isRustSource = (path: string): boolean => path.endsWith(".rs") && (path.startsWith("src/") || path.startsWith("tests/"));

type Blob = Readonly<{ path: string; sha: string }>;

/** A file to read: not a link, whose content would be the path that it leads to. */
const readEntry = (entry: unknown): readonly Blob[] => {
  if (!isRecord(entry) || entry.type !== "blob" || entry.mode === "120000") return [];
  const { path, sha } = entry;
  assert.ok(typeof path === "string" && typeof sha === "string", "unexpected file in a GitHub tree response");
  return path === MANIFEST || path === LOCK || isRustSource(path) ? [{ path, sha }] : [];
};

const readFile = async (repository: Repository, { path, sha }: Blob): Promise<readonly [string, string]> => {
  const file = await githubJson(`/repos/${repository.full_name}/git/blobs/${encodeURIComponent(sha)}`);
  const readable = isRecord(file) && file.encoding === "base64" && typeof file.content === "string";
  assert.ok(readable, `GitHub did not send ${path} of ${repository.full_name}`);
  return [path, Buffer.from(String(file.content), "base64").toString("utf8")];
};

/** One after the other: GitHub limits requests at the same time. */
const inOrder = <T, R>(items: readonly T[], action: (item: T) => Promise<R>): Promise<readonly R[]> =>
  items.reduce<Promise<readonly R[]>>(async (done, item) => [...(await done), await action(item)], Promise.resolve([]));

const withFiles = async (repository: Repository): Promise<Repository> => {
  const tree = await githubJson(`/repos/${repository.full_name}/git/trees/${encodeURIComponent(repository.default_branch)}?recursive=1`);
  assert.ok(isRecord(tree) && Array.isArray(tree.tree), `unexpected GitHub tree response for ${repository.full_name}`);
  assert.ok(tree.truncated !== true, `GitHub did not list every file of ${repository.full_name}`);
  const blobs = tree.tree.flatMap(readEntry);
  return { ...repository, files: Object.fromEntries(await inOrder(blobs, (blob) => readFile(repository, blob))) };
};

const readManifest = ({ files }: Repository): TomlResult => {
  const text = files[MANIFEST];
  if (text === undefined) return { ok: false, error: `missing ${MANIFEST}` };
  const result = parseToml(text);
  return result.ok ? result : { ok: false, error: `invalid ${MANIFEST}: ${result.error}` };
};

const roleFindings = ({ package: table }: TomlTable, role: string, family: string): readonly string[] => {
  if (!isTable(table)) return ["missing [package]"];
  return [
    ...(table.role === role ? [] : [`package.role must be ${role}`]),
    ...(table.family === family ? [] : [`package.family must be ${family}`]),
  ];
};

const auditProducer = (repository: Repository, family: string): readonly string[] => {
  const manifest = readManifest(repository);
  if (!manifest.ok) return [manifest.error];
  const { dependencies } = manifest.table;
  const depends = isTable(dependencies) && Object.keys(dependencies).length > 0;
  return [
    ...roleFindings(manifest.table, "interfaces", family),
    ...(depends ? ["interfaces producer must not depend on family producers"] : []),
  ];
};

const importFindings = ({ files }: Repository, kind: Kind, producer: Repository): readonly string[] => {
  const sources = Object.entries(files).filter(([path, text]) => isRustSource(path) && text !== "").map(([, text]) => text);
  if (sources.length === 0) return [`no Rust sources were available for ${kind} server audit`];
  const crate = producer.name.replaceAll("-", "_").replace(/\.rs$/, "");
  const name = crate.replaceAll(".", "\\.");
  const imported = new RegExp(`\\b(?:use\\s+${name}\\b|extern\\s+crate\\s+${name}\\b|${name}::)`);
  return sources.some((text) => imported.test(text)) ? [] : [`no source import of generated crate ${crate}`];
};

const consumerFindings = (repository: Repository, kind: Kind, family: string, producer: Repository): readonly string[] => {
  const manifest = readManifest(repository);
  if (!manifest.ok) return [manifest.error];
  const { dependencies } = manifest.table;
  const depends = isTable(dependencies) && dependencies[producer.full_name] !== undefined;
  return [
    ...roleFindings(manifest.table, "server", family),
    ...(depends ? [] : [`missing Zed dependency ${producer.full_name}`]),
    ...(repository.files[LOCK] === undefined ? [`missing resolver-created ${LOCK}`] : []),
    ...importFindings(repository, kind, producer),
  ];
};

const auditConsumer = (repositories: readonly Repository[], kind: Kind, family: string, producer: Repository): Consumer => {
  const names = SERVER_SUFFIXES[kind].map((suffix) => `${family}${suffix}`);
  const consumer = names
    .map((name) => repositories.find((item) => item.org === producer.org && item.name === name && !item.archived))
    .find((item) => item !== undefined);
  if (!consumer) return { repository: null, conformant: false, findings: [`missing ${kind} server repository`] };
  const findings = consumerFindings(consumer, kind, family, producer);
  return { repository: consumer.full_name, conformant: findings.length === 0, findings };
};

const auditFamilies = (repositories: readonly Repository[]): readonly Family[] =>
  [...repositories]
    .toSorted((left, right) => order(left.org, right.org) || order(left.name, right.name))
    .flatMap((producer) => {
      const family = INTERFACES.exec(producer.name)?.[1];
      if (family === undefined || producer.archived) return [];
      const findings = auditProducer(producer, family);
      const web = auditConsumer(repositories, "web", family, producer);
      const api = auditConsumer(repositories, "api", family, producer);
      return [
        {
          org: producer.org,
          family,
          interfaces: producer.full_name,
          conformant: findings.length === 0 && web.conformant && api.conformant,
          producer_findings: findings,
          web,
          api,
        },
      ];
    });

const fromGithub = async (organizations: readonly string[], deep: boolean): Promise<readonly Repository[]> => {
  const repositories = (await inOrder(organizations, (org) => listOrganization(org))).flat();
  if (!deep) return repositories;
  const families = repositories.flatMap(({ org, name }) => {
    const family = INTERFACES.exec(name)?.[1];
    return family === undefined ? [] : [`${org}/${name}`, ...Object.values(SERVER_SUFFIXES).flat().map((suffix) => `${org}/${family}${suffix}`)];
  });
  const relevant = new Set(families);
  return inOrder(repositories, async (item) => (relevant.has(`${item.org}/${item.name}`) && !item.archived ? withFiles(item) : item));
};

const fromSnapshot = (path: string): readonly Repository[] => {
  const items: unknown = JSON.parse(readFileSync(path, "utf8"));
  return Array.isArray(items) ? items.map(readRepository) : assert.fail("snapshot must be a JSON array");
};

const sortKeys = (_key: string, value: unknown): unknown =>
  isRecord(value) ? Object.fromEntries(Object.entries(value).toSorted(([left], [right]) => order(left, right))) : value;

const main = async (): Promise<number> => {
  const { values } = parseArgs({
    args: argv.slice(2),
    options: {
      snapshot: { type: "string" },
      org: { type: "string", multiple: true, default: [] },
      deep: { type: "boolean", default: false },
      output: { type: "string" },
      strict: { type: "boolean", default: false },
    },
  });
  const { snapshot, org, deep, output, strict } = values;
  assert.ok((snapshot === undefined) !== (org.length === 0), "provide either --snapshot or one or more --org values");
  const repositories = snapshot === undefined ? await fromGithub([...new Set(org)], deep) : fromSnapshot(snapshot);
  const families = auditFamilies([...new Map(repositories.map((item) => [`${item.org}/${item.name}`, item])).values()]);
  const conformant = families.filter((item) => item.conformant).length;
  const result = { schema_version: 1, family_count: families.length, conformant_count: conformant, families };
  const text = JSON.stringify(result, sortKeys, 2);
  if (output === undefined) {
    printLine(text);
  } else {
    mkdirSync(dirname(output), { recursive: true });
    writeFileSync(output, `${text}\n`);
  }
  return strict && conformant < families.length ? 1 : 0;
};

process.exitCode = await main().catch((error: unknown) => {
  const cause = error instanceof Error && error.cause instanceof Error ? `: ${error.cause.message}` : "";
  printErrorLine(`${error instanceof Error ? error.message : String(error)}${cause}`);
  return 2;
});
