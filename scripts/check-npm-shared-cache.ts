/**
 * Run with node scripts/check-npm-shared-cache.ts target/debug/zed.
 * The first two concurrent writers fetch only the pinned public ms tarball.
 */
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { basename, join } from "node:path";
import { argv, env } from "node:process";
import { binaryArgument, entriesWithPrefix, printLine, run, runNode, withTemporaryDirectory } from "./lib/harness.ts";

const SRI = "sha512-6FlzubTLZG3J2a/NVCAleEhjzq5oxgHyaCU9yYXvcLsvoVaHJq/s5xXI6/XXP6tz7R9xAOtHnSO/tXtF3WRTlA==";
const DIGEST = Buffer.from(SRI.slice("sha512-".length), "base64").toString("hex");
const MANIFEST = { dependencies: { ms: "2.1.3" } };
const FILES: readonly (readonly [string, string])[] = [
  ["package.json", JSON.stringify(MANIFEST)],
  [
    "package-lock.json",
    JSON.stringify({
      lockfileVersion: 3,
      packages: {
        "": MANIFEST,
        "node_modules/ms": {
          version: "2.1.3",
          integrity: SRI,
          resolved: "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
        },
      },
    }),
  ],
];

const binary = binaryArgument(argv, "node scripts/check-npm-shared-cache.ts target/debug/zed");

type Expectation = Readonly<{
  /** `null` leaves ZED_NATIVE_CACHE unset; an empty string sets it to nothing. */
  cache: string | null;
  offline?: boolean;
  error?: string;
}>;

const installIn = async (root: string, { cache, offline = true, error }: Expectation): Promise<void> => {
  const project = mkdtempSync(join(root, "project-"));
  FILES.forEach(([name, contents]) => writeFileSync(join(project, name), contents));
  const result = await run(binary, ["install", "--npm", "--frozen"], {
    cwd: project,
    env: {
      PATH: "",
      HOME: project,
      ...(env["NODE_EXTRA_CA_CERTS"] !== undefined && { NODE_EXTRA_CA_CERTS: env["NODE_EXTRA_CA_CERTS"] }),
      ...(cache !== null && { ZED_NATIVE_CACHE: cache }),
      ...(offline && { ZED_NPM_OFFLINE: "1" }),
    },
    timeoutMs: 60_000,
  });
  FILES.forEach(([name, contents]) => assert.equal(readFileSync(join(project, name), "utf8"), contents));
  assert.deepEqual(entriesWithPrefix(project, ".zed-npm-"), []);
  if (cache !== null) assert.ok(!existsSync(join(project, ".zed/npm")));
  if (error !== undefined) {
    assert.ok(result.status !== 0 && result.stderr.includes(error), `expected "${error}": ${JSON.stringify(result)}`);
    assert.ok(!existsSync(join(project, "node_modules")));
    return;
  }
  assert.equal(result.status, 0, result.stderr);
  await runNode('require("node:assert/strict").equal(require("ms")("42s"),42000)', {
    cwd: project,
    env,
    timeoutMs: 10_000,
  });
};

await withTemporaryDirectory(async (temporary) => {
  const root = realpathSync(temporary);
  const base = join(root, "shared cache");
  const npm = join(base, "npm");
  const blob = join(npm, `${DIGEST}.tgz`);
  const outside = join(root, "outside");
  const original = join(root, "original");
  const install = (expectation: Expectation): Promise<void> => installIn(root, expectation);
  mkdirSync(base, { mode: 0o700 });

  await install({ cache: base, error: "offline cache miss" });
  assert.ok(!existsSync(npm));
  await Promise.all([install({ cache: base, offline: false }), install({ cache: base, offline: false })]);
  assert.deepEqual(readdirSync(npm), [basename(blob)]);
  assert.equal(createHash("sha512").update(readFileSync(blob)).digest("hex"), DIGEST);
  await install({ cache: base });

  await install({ cache: null, error: "offline cache miss" });
  await install({ cache: "relative", error: "absolute" });
  await install({ cache: "", error: "absolute" });
  await install({ cache: join(root, "missing"), offline: false, error: "unsafe ZED_NATIVE_CACHE" });
  assert.ok(!existsSync(join(root, "missing")));
  await install({ cache: `${base}/../${basename(base)}`, error: "invalid ZED_NATIVE_CACHE" });
  symlinkSync(root, join(root, "alias"));
  await install({ cache: join(root, "alias", basename(base)), error: "unsafe ZED_NATIVE_CACHE" });

  for (const directory of [base, npm]) {
    chmodSync(directory, 0o755);
    await install({ cache: base, error: "owner-only" });
    chmodSync(directory, 0o700);
  }

  renameSync(npm, outside);
  symlinkSync(outside, npm);
  await install({ cache: base, error: "unsafe cache directory" });
  unlinkSync(npm);
  renameSync(outside, npm);

  renameSync(blob, original);
  symlinkSync(original, blob);
  await install({ cache: base, error: "unsafe cache file" });
  unlinkSync(blob);

  writeFileSync(blob, "corrupted");
  await install({ cache: base, error: "integrity mismatch" });
  await install({ cache: base, offline: false, error: "integrity mismatch" });
  assert.equal(readFileSync(blob, "utf8"), "corrupted");
  printLine("PASS shared npm cache, concurrent writers, isolated offline replay and refusals");
});
