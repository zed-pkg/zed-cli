/** Read a package's own identity from the manifest of each ecosystem's registry. */
import assert from "node:assert/strict";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { basename, dirname, join, parse } from "node:path";
import { isTable, parseToml, type TomlTable, type TomlValue } from "./toml.ts";

/** `version` is null when the manifest has none, so that the release takes it from the VCS tag. */
export type Identity = Readonly<{ name: string | null; version: string | null }>;

type Reader = (path: string) => Identity;

export type NativeManifest = Readonly<{ path: string; registry: string; ecosystem: string; identity: Identity }>;

type Ecosystem = Readonly<{ pattern: string; registry: string; key: string; read: Reader }>;

export const isFile = (path: string): boolean => statSync(path, { throwIfNoEntry: false })?.isFile() ?? false;

const readText = (path: string): string =>
  new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(readFileSync(path)).replace(/\r\n?/g, "\n");

export const readToml = (path: string): TomlTable => {
  const result = parseToml(readText(path));
  return result.ok ? result.table : assert.fail(`invalid TOML in ${path}: ${result.error}`);
};

const readJson = (path: string): Readonly<Record<string, unknown>> => {
  const data: unknown = JSON.parse(readText(path));
  assert.ok(typeof data === "object" && data !== null, `${path} is not a JSON object`);
  return { ...data };
};

const first = (text: string, pattern: RegExp): string | null => pattern.exec(text)?.[1] ?? null;

const scalar = (value: unknown): string | null => (value === undefined || value === null ? null : String(value));

export const subtable = (table: TomlTable, key: string): TomlTable => {
  const value: TomlValue | undefined = table[key];
  return isTable(value) ? value : {};
};

const identity = (name: unknown, version: unknown): Identity => ({ name: scalar(name), version: scalar(version) });

/** A reader for manifests in which one pattern finds the name and another the version. */
const matching =
  (name: RegExp, version: RegExp): Reader =>
  (path) => {
    const text = readText(path);
    return identity(first(text, name), first(text, version));
  };

const readPackageJson: Reader = (path) => {
  const data = readJson(path);
  return identity(data["name"], data["version"]);
};

const readPyproject: Reader = (path) => {
  const data = readToml(path);
  const project = subtable(data, "project");
  // setuptools_scm and friends derive a missing (dynamic) version from the VCS tag.
  if (Object.keys(project).length > 0) return identity(project["name"], project["version"]);
  const poetry = subtable(subtable(data, "tool"), "poetry");
  return identity(poetry["name"], poetry["version"]);
};

const readCargo: Reader = (path) => {
  const { name, version } = subtable(readToml(path), "package");
  // `version.workspace = true` inherits from a workspace root that is not part of the published
  // slice, so it cannot be resolved from here.
  return identity(name, isTable(version) ? null : version);
};

const readGoMod: Reader = (path) => identity(first(readText(path), /^module\s+(\S+)/m), null);

const readPom: Reader = (path) => {
  // Strip <parent>…</parent> so the parent's coordinates are not mistaken for this artifact's own.
  const body = readText(path).replace(/<parent>.*?<\/parent>/gs, "");
  const group = first(body, /<groupId>([^<]+)<\/groupId>/);
  const artifact = first(body, /<artifactId>([^<]+)<\/artifactId>/);
  return identity(group && artifact ? `${group}:${artifact}` : artifact, first(body, /<version>([^<]+)<\/version>/));
};

/** Gradle conventionally names the project in settings.gradle[.kts], not in the build script. */
const gradleSettingsName = (directory: string): string | null =>
  ["settings.gradle.kts", "settings.gradle"]
    .map((name) => join(directory, name))
    .filter(isFile)
    .map((path) => first(readText(path), /^\s*rootProject\.name\s*=\s*["']([^"']+)["']/m))
    .find((name) => name !== null) ?? null;

const readGradle: Reader = (path) => {
  const text = readText(path);
  const name =
    first(text, /^\s*(?:rootProject\.name|archivesName)\s*=\s*["']([^"']+)["']/m) ?? gradleSettingsName(dirname(path));
  const group = first(text, /^\s*group\s*=\s*["']([^"']+)["']/m);
  return identity(group && name ? `${group}:${name}` : name, first(text, /^\s*version\s*=\s*["']([^"']+)["']/m));
};

const readNamedToml: Reader = (path) => {
  const data = readToml(path);
  return identity(data["name"], data["version"]);
};

const readCsproj: Reader = (path) => {
  const text = readText(path);
  return identity(
    first(text, /<PackageId>([^<]+)<\/PackageId>/) ?? parse(path).name,
    first(text, /<Version>([^<]+)<\/Version>/),
  );
};

const readNimble: Reader = (path) =>
  identity(parse(path).name, first(readText(path), /^version\s*=\s*["']([^"']+)["']/m));

// Packagist takes the version from the git tag, never from composer.json.
const readComposer: Reader = (path) => identity(readJson(path)["name"], null);

/** Ecosystems whose manifest names the package but leaves versioning to the tag. */
const readNameOnly: Reader = (path) => identity(parse(path).name, null);

/** Ecosystems with no machine-readable identity in the manifest at all. */
const readUnversioned: Reader = () => identity(null, null);

const readYaml = matching(/^name:\s*(\S+)/m, /^version:\s*(\S+)/m);

const ecosystem = (pattern: string, registry: string, key: string, read: Reader): Ecosystem => ({
  pattern,
  registry,
  key,
  read,
});

// First match in a target directory wins, so more specific manifests come first.
const ECOSYSTEMS: readonly Ecosystem[] = [
  ecosystem("package.json", "npm", "npm", readPackageJson),
  ecosystem("pyproject.toml", "PyPI", "pypi", readPyproject),
  ecosystem("setup.py", "PyPI", "pypi", readUnversioned),
  ecosystem("Cargo.toml", "crates.io", "cargo", readCargo),
  ecosystem("go.mod", "Go module proxy", "go", readGoMod),
  ecosystem(
    "*.gemspec",
    "RubyGems",
    "rubygems",
    matching(/\.name\s*=\s*["']([^"']+)["']/, /\.version\s*=\s*["']([^"']+)["']/),
  ),
  ecosystem("pom.xml", "Maven Central", "maven", readPom),
  ecosystem("build.gradle.kts", "Maven Central", "gradle", readGradle),
  ecosystem("build.gradle", "Maven Central", "gradle", readGradle),
  ecosystem("build.sbt", "Maven Central", "sbt", readUnversioned),
  ecosystem("deps.edn", "Clojars", "clojure", readUnversioned),
  ecosystem("build.clj", "Clojars", "clojure", readUnversioned),
  ecosystem("pubspec.yaml", "pub.dev", "dart", readYaml),
  ecosystem("composer.json", "Packagist", "php", readComposer),
  ecosystem("mix.exs", "Hex", "elixir", matching(/app:\s*:(\w+)/, /version:\s*["']([^"']+)["']/)),
  ecosystem("rebar.config", "Hex", "erlang", readUnversioned),
  ecosystem("gleam.toml", "Hex", "gleam", readNamedToml),
  ecosystem("*.csproj", "NuGet", "dotnet", readCsproj),
  ecosystem("*.fsproj", "NuGet", "dotnet", readCsproj),
  ecosystem("*.psd1", "PowerShell Gallery", "powershell", readNameOnly),
  ecosystem("Package.swift", "Swift Package Index", "swift", readUnversioned),
  ecosystem("*.cabal", "Hackage", "haskell", readYaml),
  ecosystem("Project.toml", "Julia General", "julia", readNamedToml),
  ecosystem("*.nimble", "nimble", "nim", readNimble),
  ecosystem("shard.yml", "shards", "crystal", readYaml),
  ecosystem(
    "*.rockspec",
    "LuaRocks",
    "lua",
    matching(/^package\s*=\s*["']([^"']+)["']/m, /^version\s*=\s*["']([^"']+)["']/m),
  ),
  ecosystem(
    "build.zig.zon",
    "zig fetch",
    "zig",
    matching(/\.name\s*=\s*\.?["]?([\w-]+)["]?/, /\.version\s*=\s*["]([^"]+)["]/),
  ),
  ecosystem("*.opam", "opam", "ocaml", readNameOnly),
  ecosystem("dune-project", "opam", "ocaml", readUnversioned),
  ecosystem("DESCRIPTION", "CRAN", "r", matching(/^Package:\s*(\S+)/m, /^Version:\s*(\S+)/m)),
  ecosystem("CMakeLists.txt", "source / CMake", "cmake", readUnversioned),
];

const matchingFile = (directory: string, pattern: string): string | null => {
  if (!pattern.startsWith("*")) {
    const path = join(directory, pattern);
    return isFile(path) ? path : null;
  }
  const [name] = readdirSync(directory)
    .filter((entry) => entry.endsWith(pattern.slice(1)))
    .toSorted();
  return name === undefined ? null : join(directory, name);
};

/** Locate and read the native manifest at a target's root. */
export const findNativeManifest = (directory: string): NativeManifest | null => {
  for (const { pattern, registry, key, read } of ECOSYSTEMS) {
    const path = matchingFile(directory, pattern);
    if (path !== null) return { path, registry, ecosystem: key, identity: read(path) };
  }
  return null;
};

/**
 * Strip ecosystem-specific suffixes that are not part of the upstream version. LuaRocks appends a
 * rockspec revision: `0.1.0-1` is version 0.1.0, revision 1.
 */
export const upstreamVersion = (ecosystemKey: string, version: string): string =>
  ecosystemKey === "lua" ? version.replace(/-\d+$/, "") : version;

/** The native manifest policy that disables this registry, if there is one. */
export const nativePublishOptOut = ({ path, ecosystem: key }: NativeManifest): string | null => {
  if (key === "dart") {
    return /^publish_to:\s*(?:none|["']none["'])(?:\s*#.*)?$/m.test(readText(path)) ? "publish_to: none" : null;
  }
  if (key === "cargo") {
    const publish = subtable(readToml(path), "package")["publish"];
    if (publish === false) return "publish = false";
    return Array.isArray(publish) && !publish.includes("crates-io") ? "publish excludes crates.io" : null;
  }
  return key === "npm" && readJson(path)["private"] === true ? "private: true" : null;
};

export const manifestName = (manifest: NativeManifest): string => manifest.identity.name || basename(manifest.path);
