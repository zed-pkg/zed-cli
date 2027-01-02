# Role-based Zed dependency contract

`tools/role-contract/zed-role-contract.ts` inventories a local cohort of Zed package manifests, validates the canonical role graph, and can transactionally repair missing or stale role dependencies.

Both tools need Node 24 and no packages.

The tool reads producer identity and version directly from each producer's `.zpkg.toml`. It never guesses an organization, package name, source, or version.

## Role metadata

Canonical suffixes are recognized as a compatibility heuristic. Repositories with ambiguous names must declare both fields in `[package]`:

```toml
[package]
role = "server"
family = "example"
```

Supported normalized roles are `interfaces`, `clients`, `lib`, `server`, `cli`, `mcp`, and `e2e`. `*-libs` normalizes to `lib`; API and web servers normalize to `server`.

## Audit and check

```sh
node tools/role-contract/zed-role-contract.ts audit /path/to/cohort \
  --output role-audit.json
node tools/role-contract/zed-role-contract.ts check /path/to/cohort
```

`audit` always emits the machine-readable inventory and findings. `check` exits 2 when any blocker exists. Neither mode mutates manifests or lockfiles.

## Transactional fix

Preview exact edits and lock-refresh commands:

```sh
node tools/role-contract/zed-role-contract.ts fix /path/to/cohort \
  --dry-run \
  --output role-fix-plan.json
```

Apply the plan and refresh every affected lock with the installed Zed CLI:

```sh
node tools/role-contract/zed-role-contract.ts fix /path/to/cohort \
  --lock-command "zed install" \
  --output role-fix-result.json
```

`fix` only edits `DEPENDENCY_MISSING` and `DEPENDENCY_CONSTRAINT_STALE` findings backed by exact producer manifests in the scanned cohort. It refuses to mutate when it sees an ambiguous role, missing producer, role conflict, malformed manifest, invalid dependency value, or dependency cycle.

The editor preserves comments, unknown tables, key spelling, whitespace around existing assignments, and inline comments. Missing dependencies are inserted into the existing `[dependencies]` table or a new table is appended. Every revised document is parsed again before it is written. It may differ from the old one only in the planned versions; otherwise `fix` stops, for example for `dependencies = { … }` on one line.

Manifest and lock changes form one cohort transaction:

1. snapshot every affected `.zpkg.toml` and `.zpkg.lock`;
2. atomically replace the revised manifests;
3. run the configured lock command in each changed package root;
4. require a resulting `.zpkg.lock` in every package;
5. re-audit the complete cohort;
6. restore every manifest and lock snapshot if any command or validation fails.

Ctrl-C and `kill` stop the lock command and then restore the files; a second Ctrl-C kills a lock command that does not stop. Nothing can restore them if the program is killed or the computer stops: check the folders with your version control then, because the next `fix` cannot see that a lock is old. Run only one `fix` at a time on the same folders, and don't edit their manifests meanwhile.

If a file cannot be restored, the others still are. The status is then `rollback-failed`, and `not_restored` names the file.

Links below the given folders are not followed, so `fix` does not reach linked packages in `zed_modules` or the shared store. Packages installed with `--install-mode copy` are ordinary folders and are scanned like the others: give `fix` folders without them.

A successful second `fix` run is a no-op and does not run the lock command again. This makes the command suitable for pre-build checks, controlled fleet migrations, and CI idempotency tests.

The default lock command is `zed install`. Automated migrations should pass an exact trusted executable or wrapper through `--lock-command` so the lock-refresh implementation is explicit in logs and reproducible across environments.
