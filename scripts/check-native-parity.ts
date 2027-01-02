#!/usr/bin/env node
/**
 * Cross-check a polyglot `.zpkg.toml` against each target's NATIVE manifest.
 *
 * A `[targets.<lang>]` slice is published twice from one commit: to zpkg.tech under its zed name,
 * and to that ecosystem's own registry (npm, PyPI, crates.io, Maven Central, RubyGems, pub.dev,
 * Hex, Packagist, NuGet, …) under its native name. Two manifests describe one release, and nothing
 * in zed links them — so this script is the drift gate.
 *
 * It reports, per target:
 *
 *   * the zed coordinates      (`org/name@version`)
 *   * the native registry it would publish to
 *   * the native coordinates   (`name@version`, where the ecosystem records them)
 *   * whether the two versions agree
 *
 * Exit codes:
 *   0  every target agrees (gaps may still be reported)
 *   1  drift, a missing target dir, or --strict with gaps outstanding
 *   2  bad invocation
 *
 * Many ecosystems (Go, Swift, Packagist, opam, …) carry no version in their manifest at all: they
 * are versioned purely by VCS tag. Those are reported as `from VCS tag` rather than treated as
 * drift. Go additionally needs the tag `<subdir>/vX.Y.Z` when the module lives in a subdirectory,
 * which zed's repo-global `[publish].tag_format` cannot express — that is reported as a gap.
 *
 * Usage:
 *     node scripts/check-native-parity.ts [REPO_ROOT] [--strict] [--json] [--declared-only]
 *
 * `--declared-only` limits native dry-run output to targets carrying an explicit
 * `[targets.<name>.native]` route. Targets without a route remain Zed packages; CI must not infer
 * an upload merely because a native manifest exists.
 */
import assert from "node:assert/strict";
import { realpathSync, statSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { argv } from "node:process";
import { printErrorLine, printLine } from "./lib/harness.ts";
import {
  findNativeManifest,
  isFile,
  manifestName,
  type NativeManifest,
  nativePublishOptOut,
  readToml,
  subtable,
  upstreamVersion,
} from "./lib/native-manifests.ts";
import { isTable, type TomlTable } from "./lib/toml.ts";

const NONE = "—";
const HEADER = ["target", "zed package", "native registry", "native package", "status"] as const;

type Row = readonly [target: string, zed: string, registry: string, native: string, status: string];

type Package = Readonly<{ org: string; name: string; version: string; tagFormat: string }>;

type Target = Readonly<{
  key: string;
  dir: string;
  /** `dir` without surrounding slashes. */
  subdir: string;
  zedName: string;
  hasNativeRoute: boolean;
  nativeTagFormat: string | null;
}>;

/**
 * `problems` are drift the repo can fix today and must: they fail the build. `gaps` are things zed
 * cannot yet express, so they are reported loudly but do not fail unless --strict. Flip a gap into
 * a problem once the feature lands, and this gate starts enforcing it.
 */
type Report = Readonly<{
  rows: readonly Row[];
  matrix: readonly Readonly<Record<string, string>>[];
  problems: readonly string[];
  gaps: readonly string[];
}>;

type Note = Readonly<{ note: string; shown: string; problem?: string; gap?: string }>;

const EMPTY: Report = { rows: [], matrix: [], problems: [], gaps: [] };

const merge = (left: Report, right: Partial<Report>): Report => ({
  rows: [...left.rows, ...(right.rows ?? [])],
  matrix: [...left.matrix, ...(right.matrix ?? [])],
  problems: [...left.problems, ...(right.problems ?? [])],
  gaps: [...left.gaps, ...(right.gaps ?? [])],
});

const isWholeRepository = (subdir: string): boolean => subdir === "" || subdir === ".";

const requiredString = (table: TomlTable, key: string, where: string): string => {
  const value = table[key];
  return typeof value === "string" ? value : assert.fail(`.zpkg.toml: ${where} needs a string \`${key}\``);
};

const optionalString = (table: TomlTable, key: string): string | null => {
  const value = table[key];
  return typeof value === "string" && value !== "" ? value : null;
};

const formatTag = (template: string, version: string): string =>
  template.replace(/\{\{|\}\}|\{([^{}]*)\}/g, (match, field?: string) => {
    if (field === undefined) return match.slice(1);
    return field === "version" ? version : assert.fail(`unknown field in tag_format \`${template}\`: ${match}`);
  });

const readTarget = (packageName: string, key: string, section: unknown): Target => {
  const where = `[targets.${key}]`;
  const table = isTable(section) ? section : assert.fail(`.zpkg.toml: ${where} is not a table`);
  const dir = requiredString(table, "dir", where);
  const native = table["native"];
  return {
    key,
    dir,
    subdir: dir.replace(/^\/+|\/+$/g, ""),
    zedName: optionalString(table, "name") ?? `${packageName}-${key}`,
    hasNativeRoute: native !== undefined,
    nativeTagFormat: isTable(native) ? optionalString(native, "tag_format") : null,
  };
};

/**
 * `dir = "."` is the sanctioned whole-repository target (doc 18): it ships every language as one
 * artifact alongside the isolated slices, and `zed pack` exempts it from the nested-manifest guard
 * by design. Every OTHER target must be an isolated root — a language target that contains another
 * language target would put the inner language's bytes in the outer artifact, which is exactly what
 * doc 17 exists to prevent.
 */
const nestingProblems = (targets: readonly Target[]): readonly string[] => {
  const slices = targets.filter(({ subdir }) => !isWholeRepository(subdir));
  return slices.flatMap((inner) =>
    slices
      .filter((outer) => outer.key !== inner.key)
      .filter((outer) => inner.subdir === outer.subdir || inner.subdir.startsWith(`${outer.subdir}/`))
      .map(
        (outer) =>
          `[targets.${inner.key}] dir \`${inner.subdir}\` is nested inside [targets.${outer.key}] ` +
          `dir \`${outer.subdir}\`; the outer slice would contain the inner language`,
      ),
  );
};

/** A Go module below a subdirectory must be tagged `<subdir>/vX.Y.Z`, or the proxy cannot find it. */
const goTagNote = (pkg: Package, target: Target, shown: string): Note => {
  const { key, subdir } = target;
  const expected = `${subdir}/v${pkg.version}`;
  // A target may override the repo-global tag template. Honor it before reporting the gap, or the
  // gate keeps flagging repos that have already declared the fix.
  if (target.nativeTagFormat !== null) {
    const produced = formatTag(target.nativeTagFormat, pkg.version);
    const note = `tag \`${produced}\``;
    if (produced === expected) return { note, shown };
    return {
      note,
      shown,
      problem:
        `[targets.${key}.native] tag_format produces \`${produced}\`, but the ` +
        `module proxy resolves this subdirectory module by \`${expected}\``,
    };
  }
  return {
    note: `tag \`${expected}\``,
    shown,
    gap:
      `[targets.${key}] is a Go module in \`${subdir}/\`, so the module proxy ` +
      `requires the tag \`${expected}\` — but [publish].tag_format is repo-global ` +
      `(\`${pkg.tagFormat}\`), so zed can only create ` +
      `\`${formatTag(pkg.tagFormat, pkg.version)}\`. Declare ` +
      `[targets.${key}.native] tag_format = "${subdir}/v{version}".`,
  };
};

const versionNote = (pkg: Package, target: Target, native: NativeManifest): Note => {
  const name = manifestName(native);
  const { version } = native.identity;
  if (version === null) {
    if (native.ecosystem === "go") return goTagNote(pkg, target, name);
    const { nativeTagFormat } = target;
    return {
      note: nativeTagFormat === null ? "from VCS tag" : `tag \`${formatTag(nativeTagFormat, pkg.version)}\``,
      shown: name,
    };
  }
  const shown = `${name}@${version}`;
  if (upstreamVersion(native.ecosystem, version) === pkg.version) return { note: "ok", shown };
  return {
    note: "DRIFT",
    shown,
    problem:
      `[targets.${target.key}] version drift: .zpkg.toml says ${pkg.version}, ` +
      `${target.dir}/${basename(native.path)} says ${version}`,
  };
};

const inspectTarget = (root: string, pkg: Package, declaredOnly: boolean, target: Target): Partial<Report> => {
  const zed = `${pkg.org}/${target.zedName}@${pkg.version}`;
  const zedOnly = (status: string): Partial<Report> => ({ rows: [[target.key, zed, NONE, NONE, status]] });
  const directory = resolve(root, target.dir);
  if (!statSync(directory, { throwIfNoEntry: false })?.isDirectory()) {
    return { problems: [`[targets.${target.key}] dir \`${target.dir}\` does not exist`] };
  }
  // The whole-repository target is zpkg.tech-only by rule, not by accident: `Manifest::validate`
  // rejects a native route on `dir = "."` outright. Without this, a repo that keeps its own tooling
  // manifest at the root (a workspace package.json, say) gets that manifest mistaken for the
  // repository target's identity, and the native dry-run then tries to publish the entire repo.
  if (isWholeRepository(target.subdir)) return zedOnly("zed only (whole repository)");
  if (declaredOnly && !target.hasNativeRoute) return zedOnly("zed only (no native route)");
  const native = findNativeManifest(directory);
  // Not drift: plenty of languages (shell, matlab) have no registry. This slice is zpkg.tech-only.
  if (native === null) return zedOnly("zed only");

  const { note, shown, problem, gap } = versionNote(pkg, target, native);
  const findings = { problems: problem === undefined ? [] : [problem], gaps: gap === undefined ? [] : [gap] };
  const optOut = nativePublishOptOut(native);
  if (optOut !== null) return { ...findings, rows: [[target.key, zed, NONE, shown, `${note}; ${optOut}`]] };
  return {
    ...findings,
    rows: [[target.key, zed, native.registry, shown, note]],
    matrix: [
      {
        target: target.key,
        dir: target.dir,
        // The packed artifact for this slice. A native dry-run must run against what `zed pack`
        // emits, not against the source subtree: packing strips dev files, hoists the repo's
        // LICENSE into every slice, and substitutes the derived single-target manifest. Run it on
        // the source tree and pub.dev rejects the package for a missing LICENSE that the shipped
        // artifact actually has.
        artifact: `${pkg.org}-${target.zedName}-${pkg.version}.tar.gz`,
        registry: native.registry,
        ecosystem: native.ecosystem,
        native: shown,
      },
    ],
  };
};

/** JSON with the spacing and ASCII escapes that consumers of this output have always received. */
const matrixJson = (matrix: Report["matrix"]): string => {
  const text = (value: string): string =>
    JSON.stringify(value).replace(/[\u007f-\uffff]/g, (unit) => `\\u${unit.charCodeAt(0).toString(16).padStart(4, "0")}`);
  const objects = matrix.map(
    (row) => `{${Object.entries(row).map(([key, value]) => `${text(key)}: ${text(value)}`).join(", ")}}`,
  );
  return `{"include": [${objects.join(", ")}]}`;
};

const width = (text: string): number => [...text].length;

const printTable = (rows: readonly Row[]): void => {
  const widths = HEADER.map((_, column) => Math.max(...[HEADER, ...rows].map((row) => width(row[column] ?? ""))));
  const line = (cells: readonly string[]): string =>
    cells
      .map((cell, column) => cell + " ".repeat((widths[column] ?? 0) - width(cell)))
      .join("  ")
      .trimEnd();
  printLine(line(HEADER));
  printLine(widths.map((size) => "-".repeat(size)).join("  "));
  rows.forEach((row) => printLine(line(row)));
};

const printReport = ({ rows, problems, gaps }: Report, strict: boolean): number => {
  printTable(rows);
  const nativeCount = rows.filter(([, , registry]) => registry !== NONE).length;
  printLine(
    `\n${rows.length} target(s): ${nativeCount} publishable to a native registry, ` +
      `${rows.length - nativeCount} to zpkg.tech only`,
  );
  if (gaps.length > 0) {
    printLine(`\n${gaps.length} unsupported-by-zed gap(s):`);
    gaps.forEach((gap) => printLine(`  ! ${gap}`));
  }
  if (problems.length > 0) {
    printErrorLine(`\n${problems.length} problem(s):`);
    problems.forEach((problem) => printErrorLine(`  - ${problem}`));
    return 1;
  }
  if (gaps.length > 0 && strict) {
    printErrorLine("--strict: treating gaps as failures");
    return 1;
  }
  return 0;
};

const main = (args: readonly string[]): number => {
  const requested = resolve(args.find((argument) => !argument.startsWith("-")) ?? ".");
  const root = statSync(requested, { throwIfNoEntry: false }) ? realpathSync(requested) : requested;
  const manifestPath = join(root, ".zpkg.toml");
  if (!isFile(manifestPath)) {
    printErrorLine(`error: no .zpkg.toml at ${root}`);
    return 2;
  }

  const manifest = readToml(manifestPath);
  const section = subtable(manifest, "package");
  const pkg: Package = {
    org: requiredString(section, "org", "[package]"),
    name: requiredString(section, "name", "[package]"),
    version: requiredString(section, "version", "[package]"),
    tagFormat: optionalString(subtable(manifest, "publish"), "tag_format") ?? "v{version}",
  };
  const targets = Object.entries(subtable(manifest, "targets")).map(([key, value]) => readTarget(pkg.name, key, value));
  const emitJson = args.includes("--json");
  if (targets.length === 0) {
    printLine(
      emitJson ? matrixJson([]) : `${pkg.org}/${pkg.name}@${pkg.version} declares no [targets]; nothing to check.`,
    );
    return 0;
  }

  const report = targets
    .toSorted((left, right) => (left.key < right.key ? -1 : 1))
    .map((target) => inspectTarget(root, pkg, args.includes("--declared-only"), target))
    .reduce(merge, { ...EMPTY, problems: nestingProblems(targets) });
  if (emitJson) {
    printLine(matrixJson(report.matrix));
    return report.problems.length > 0 ? 1 : 0;
  }
  return printReport(report, args.includes("--strict"));
};

process.exitCode = main(argv.slice(2));
