/**
 * Run node scripts/check-cargo-vendor.ts target/debug/zed-cargo-vendor.
 * Set ZED_CRATE_DIR to an existing directory of .crate files for offline replay.
 */
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { argv, env } from "node:process";
import {
  binaryArgument,
  entriesWithPrefix,
  type Environment,
  printLine,
  run,
  withTemporaryDirectory,
} from "./lib/harness.ts";
import { type TarEntry, tarGz } from "./lib/tar.ts";

const CHECKSUM = "8f42a60cbdf9a97f5d2305f08a87dc4e09308d1276d28c869c684d7777685682";
const LOCK = `version = 4

[[package]]
name = "consumer"
version = "0.1.0"
dependencies = [
 "itoa",
]

[[package]]
name = "itoa"
version = "1.0.18"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "${CHECKSUM}"
`;

const REFUSED = [
  "checksum mismatch",
  "unsupported source",
  "invalid archive path",
  "expected regular file",
  "identity mismatch",
  "duplicate package",
] as const;

type Refusal = (typeof REFUSED)[number];

const binary = binaryArgument(argv, "node scripts/check-cargo-vendor.ts target/debug/zed-cargo-vendor");

/** Vendor the locked crates of `root`; with `error`, require exactly that refusal. */
const vendor = async (root: string, environment: Environment, error?: string): Promise<void> => {
  const result = await run(binary, [], { cwd: root, env: { ...environment, PATH: "" }, timeoutMs: 45_000 });
  if (error === undefined) {
    assert.equal(result.status, 0, result.stderr);
  } else {
    assert.ok(result.status === 1 && result.stderr.includes(error), `expected "${error}": ${result.stderr}`);
  }
  assert.deepEqual(entriesWithPrefix(root, ".zed-crates-"), [], "staging leak");
};

const install = async (root: string, name: string, error?: string): Promise<void> => {
  const result = await run(binary, ["--install-bin", name], { cwd: root, env, timeoutMs: 120_000 });
  if (error === undefined) {
    assert.equal(result.status, 0, result.stderr);
  } else {
    assert.ok(result.status !== 0 && result.stderr.includes(error), `expected "${error}": ${result.stderr}`);
  }
  const staging = [".zed-install-", ".zed-crates-"].flatMap((prefix) => entriesWithPrefix(root, prefix));
  assert.deepEqual(staging, [], "staging leak");
};

const writeConsumer = (root: string): void => {
  mkdirSync(join(root, "src"));
  writeFileSync(join(root, "Cargo.lock"), LOCK);
  writeFileSync(
    join(root, "Cargo.toml"),
    '[package]\nname="consumer"\nversion="0.1.0"\nedition="2021"\n[dependencies]\nitoa="=1.0.18"\n',
  );
  writeFileSync(join(root, "src/main.rs"), 'fn main(){println!("{}", itoa::Buffer::new().format(42));}');
};

const checkInstalledBinary = async (root: string): Promise<void> => {
  await install(root, "../escape", "invalid binary name");
  await install(root, "consumer");
  const installed = await run(join(root, "zed-rust-bin/consumer"), [], { cwd: root, env, timeoutMs: 10_000 });
  assert.ok(installed.status === 0 && installed.stdout === "42\n", "wrong installed executable output");
  await install(root, "consumer", "destination exists");
  assert.ok(!existsSync(join(root, ".cargo")) && !existsSync(join(root, "zed-vendor")), "unexpected project changes");
  printLine("PASS frozen Cargo binary install RESULT:42 and no-clobber");
};

const checkOfflineConsumer = async (root: string): Promise<void> => {
  await vendor(root, env);
  await vendor(root, env, "destination exists");
  mkdirSync(join(root, ".cargo"));
  writeFileSync(
    join(root, ".cargo/config.toml"),
    '[source.crates-io]\nreplace-with="zed"\n[source.zed]\ndirectory="zed-vendor"\n',
  );
  const cargoRun = (target: string) =>
    run("cargo", ["run", "--offline", "--locked", "--quiet"], {
      cwd: root,
      env: { ...env, CARGO_HOME: join(root, "empty"), CARGO_NET_OFFLINE: "true", CARGO_TARGET_DIR: join(root, target) },
      timeoutMs: 90_000,
    });
  const clean = await cargoRun("target");
  assert.equal(clean.status, 0, clean.stderr);
  assert.ok(
    clean.stdout === "42\n" && readFileSync(join(root, "Cargo.lock"), "utf8") === LOCK,
    "unexpected consumer result",
  );
  appendFileSync(join(root, "zed-vendor/itoa-1.0.18/src/lib.rs"), "\n");
  const tampered = await cargoRun("fresh");
  assert.ok(
    tampered.status !== 0 && tampered.stderr.includes("checksum"),
    `Cargo did not reject modified source: ${tampered.stderr}`,
  );
  printLine("PASS real offline consumer, collision refusal and tamper rejection");
};

const refusedEntry = (refusal: Refusal): TarEntry => {
  const path = `itoa-1.0.18/${refusal === "invalid archive path" ? "../outside" : "Cargo.toml"}`;
  return refusal === "expected regular file"
    ? { kind: "symlink", path, target: "../outside" }
    : { kind: "file", path, contents: '[package]\nname="wrong"\nversion="1.0.18"' };
};

/** The lock that goes with a crate whose real checksum is `actual`. */
const refusedLock = (refusal: Refusal, actual: string): string => {
  const lock = LOCK.replaceAll(CHECKSUM, actual);
  switch (refusal) {
    case "checksum mismatch":
      return LOCK;
    case "unsupported source":
      return lock.replaceAll("github.com", "example.invalid");
    case "duplicate package":
      return lock + lock.slice(lock.lastIndexOf("[[package]]"));
    case "invalid archive path":
    case "expected regular file":
    case "identity mismatch":
      return lock;
  }
};

await withTemporaryDirectory(async (root) => {
  writeConsumer(root);
  await checkInstalledBinary(root);
  await checkOfflineConsumer(root);
});

for (const refusal of REFUSED) {
  await withTemporaryDirectory(async (root) => {
    const blob = tarGz([refusedEntry(refusal)]);
    writeFileSync(join(root, "itoa-1.0.18.crate"), blob);
    writeFileSync(join(root, "Cargo.lock"), refusedLock(refusal, createHash("sha256").update(blob).digest("hex")));
    await vendor(root, { ...env, ZED_CRATE_DIR: root }, refusal);
    assert.ok(!existsSync(join(root, "zed-vendor")) && !existsSync(join(root, "outside")), "partial publication");
    printLine(`PASS ${refusal}`);
  });
}
