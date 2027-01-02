/** Small process and filesystem helpers shared by the TypeScript check scripts. */
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, readdirSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export type Environment = Readonly<Record<string, string | undefined>>;

export type Outcome = Readonly<{
  /** Exit status, or `null` when a signal ended the process. */
  status: number | null;
  stdout: string;
  stderr: string;
}>;

export type RunOptions = Readonly<{ cwd: string; env: Environment; timeoutMs: number }>;

const MAX_OUTPUT_BYTES = 64 * 1024 * 1024;

/** Run a program to completion. A nonzero exit is a result; a timeout or a failed start rejects. */
export const run = (command: string, args: readonly string[], options: RunOptions): Promise<Outcome> =>
  new Promise((resolve, reject) => {
    execFile(
      command,
      args,
      {
        cwd: options.cwd,
        env: options.env,
        timeout: options.timeoutMs,
        killSignal: "SIGKILL",
        maxBuffer: MAX_OUTPUT_BYTES,
        encoding: "utf8",
      },
      (error, stdout, stderr) => {
        if (error === null) {
          resolve({ status: 0, stdout, stderr });
        } else if (typeof error.code === "number") {
          resolve({ status: error.code, stdout, stderr });
        } else if (error.signal && !error.killed) {
          resolve({ status: null, stdout, stderr });
        } else {
          reject(error);
        }
      },
    );
  });

/** Run JavaScript with the Node that runs this script, and require success. */
export const runNode = async (source: string, options: RunOptions): Promise<void> => {
  const result = await run(process.execPath, ["-e", source], options);
  assert.equal(result.status, 0, `the Node consumer failed: ${result.stderr}`);
};

/** The program under test: the script's only argument, which must exist. */
export const binaryArgument = (argv: readonly string[], usage: string): string => {
  const argument = argv[2];
  assert.ok(argument, `usage: ${usage}`);
  return realpathSync(argument);
};

/** Give `body` a new directory and remove it afterwards, also on failure. */
export const withTemporaryDirectory = async (body: (directory: string) => Promise<void>): Promise<void> => {
  const directory = mkdtempSync(join(tmpdir(), "zed-check-"));
  try {
    await body(directory);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
};

/** Names in `directory` that start with `prefix`, such as leftover staging directories. */
export const entriesWithPrefix = (directory: string, prefix: string): readonly string[] =>
  readdirSync(directory).filter((name) => name.startsWith(prefix));

export const printLine = (line: string): void => {
  process.stdout.write(`${line}\n`);
};

export const printErrorLine = (line: string): void => {
  process.stderr.write(`${line}\n`);
};
