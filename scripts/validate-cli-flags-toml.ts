#!/usr/bin/env node
/** Independent TOML/fail-closed preflight for package-owned flags2env contracts. */
import { readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { printErrorLine, printLine } from "./lib/harness.ts";
import { isTable, parseToml, type TomlResult, type TomlTable } from "./lib/toml.ts";

const PRIMARY = ".cli-flags.toml";
const ENV_OUTPUTS = ["command_env", "unknown_options_env", "errors_env"] as const;
const REQUIRED_GLOBAL_FLAGS = ["no_mirrors", "trust_mirror_metadata"] as const;

const isFile = (path: string): boolean => statSync(path, { throwIfNoEntry: false })?.isFile() ?? false;

/** Resolve links, so that two names of one contract are checked once. */
const canonical = (path: string): string => (isFile(path) ? realpathSync(path) : path);

const contractPaths = (root: string): readonly string[] => {
  const others = readdirSync(root).filter((name) => name.startsWith(".") && name.endsWith("-cli-flags.toml"));
  return [...new Set([PRIMARY, ...others.toSorted()].map((name) => canonical(join(root, name))))];
};

const readContract = (path: string): TomlResult => {
  try {
    return parseToml(new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(readFileSync(path)));
  } catch (error) {
    return { ok: false, error: error instanceof Error ? error.message : String(error) };
  }
};

const envOutputErrors = (name: string, parse: TomlTable): readonly string[] => {
  const values = ENV_OUTPUTS.map((key) => parse[key]);
  if (values.some((value) => typeof value !== "string" || value.trim() === "")) {
    return [`${name}: parse env outputs must be nonblank strings`];
  }
  return new Set(values).size === values.length ? [] : [`${name}: parse env outputs must be distinct`];
};

const parseTableErrors = (name: string, contract: TomlTable): readonly string[] => {
  const parse = contract["parse"];
  if (!isTable(parse)) return [`${name}: missing [parse] table`];
  return [
    ...(parse["allow_unknown"] === false ? [] : [`${name}: parse.allow_unknown must be false`]),
    ...envOutputErrors(name, parse),
  ];
};

const globalFlagErrors = (primary: TomlTable): readonly string[] => {
  const flags = primary["flags"];
  return REQUIRED_GLOBAL_FLAGS.filter((flag) => !isTable(flags) || !(flag in flags)).map(
    (flag) => `${PRIMARY}: missing required global flag ${flag}`,
  );
};

const main = (root: string): number => {
  const paths = contractPaths(root);
  const contracts = paths.map((path) => ({
    name: basename(path),
    result: isFile(path) ? readContract(path) : null,
  }));
  const errors = contracts.flatMap(({ name, result }) => {
    if (result === null) return [`missing flags contract: ${name}`];
    return result.ok ? parseTableErrors(name, result.table) : [`invalid TOML in ${name}: ${result.error}`];
  });
  const primary = contracts[0]?.result;
  const allErrors = [...errors, ...(primary?.ok ? globalFlagErrors(primary.table) : [])];
  if (allErrors.length > 0) {
    allErrors.forEach((error) => printErrorLine(`error: ${error}`));
    return 1;
  }
  printLine(`validated root flags2env TOML contracts: ${paths.toSorted().map((path) => basename(path)).join(", ")}`);
  return 0;
};

process.exitCode = main(dirname(import.meta.dirname));
