/**
 * Write gzipped ustar archives for the install checks.
 *
 * The checks need archives that ordinary tools refuse to make (`..` paths, links, duplicate
 * entries), so entries are written exactly as given, without any validation of their paths.
 */
import assert from "node:assert/strict";
import { gzipSync } from "node:zlib";

export type TarEntry =
  | Readonly<{ kind: "file"; path: string; contents: string }>
  | Readonly<{ kind: "symlink"; path: string; target: string }>;

const BLOCK = 512;
const CHECKSUM_OFFSET = 148;

const octal = (value: number, width: number): string => `${value.toString(8).padStart(width - 1, "0")}\0`;

const padded = (data: Buffer): Buffer =>
  Buffer.concat([data, Buffer.alloc((BLOCK - (data.length % BLOCK)) % BLOCK)]);

const header = (entry: TarEntry, size: number): Buffer => {
  const link = entry.kind === "symlink" ? entry.target : "";
  assert.ok(Buffer.byteLength(entry.path) <= 100, `tar path is too long: ${entry.path}`);
  assert.ok(Buffer.byteLength(link) <= 100, `tar link target is too long: ${link}`);
  const block = Buffer.alloc(BLOCK);
  block.write(entry.path, 0);
  block.write(octal(0o644, 8), 100);
  block.write(octal(0, 8), 108);
  block.write(octal(0, 8), 116);
  block.write(octal(size, 12), 124);
  block.write(octal(0, 12), 136);
  block.write(" ".repeat(8), CHECKSUM_OFFSET);
  block.write(entry.kind === "symlink" ? "2" : "0", 156);
  block.write(link, 157);
  block.write("ustar\u000000", 257);
  const checksum = block.reduce((sum, byte) => sum + byte, 0);
  block.write(`${checksum.toString(8).padStart(6, "0")}\0 `, CHECKSUM_OFFSET);
  return block;
};

export const tarGz = (entries: readonly TarEntry[]): Buffer => {
  const blocks = entries.flatMap((entry) => {
    const contents = Buffer.from(entry.kind === "file" ? entry.contents : "");
    return [header(entry, contents.length), padded(contents)];
  });
  return gzipSync(Buffer.concat([...blocks, Buffer.alloc(2 * BLOCK)]));
};
