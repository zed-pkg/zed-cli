# Atto package admission

Zed verifies a downloaded archive while copying it into an anonymous temporary file. Extraction reads the same handle, so changing the original path after verification cannot change the published bytes. The copy is bounded by the original file size plus one byte to detect growth. Temporary disk use is proportional to compressed size. This property assumes a private process and does not cover power loss.

## Run the checks

From the repository root on a Linux host, run the following commands.

```sh
node formal/atto-package/two_writer_model.cjs
rustc --edition=2021 --test -D warnings formal/atto-package/tests/two_writer_model.rs -o /tmp/atto-model
/tmp/atto-model
cargo test --locked --test atto_store_refinement
cargo test --locked --lib store::tests::snapshot
```

The concrete tests exercise matching and mismatched artifacts in both orders, as well as simultaneous writers. Separate tar and ZIP tests replace the original file and overwrite its bytes after verification. Actual thread schedules provide examples of store behavior. A full proof would need to cover all filesystem schedules and failure points.

## Compiler execution

Run `bash formal/atto-package/check-guest.sh target/debug/zed "$JAVA_CP" "$GRAAL_CP"` with the independent classpaths described in `scripts/check-atto-shared-lock.sh`. The script publishes the exact `package_safety.atto` file to a temporary file registry, restores it with frozen locks and compares the installed source with the original. For each compiler the guest calls the three predicates across all 32 Boolean input combinations and runs the built-in self-check. This tests policy evaluation in a guest. It does not establish that all real registry inputs satisfy those predicates.

## Finite models

The historical Node model explores 302 states and 1,239 transitions through depth 12. It requires evidence of a mismatch, a crash, a store race and frozen installation. The Rust tests in `tests/` explore the two-writer abstraction to exhaustion and check 320 states, 1,408 transitions and maximum shortest-path depth 15. An independent transition check requires preservation of the other writer, immutable store contents and valid project links. Five forged edges must fail.

The reservation model has two clients, three units of capacity and two generations per client. It explores 641 states and 8,704 transitions including no-ops. Charges survive cancellation and completion until cleanup is acknowledged. Tests check every bounded action and candidate poststate, reject missing, duplicate or extra edges, and exercise generation exhaustion. These results apply to the finite abstraction. They leave production quota enforcement, durable cleanup and unbounded lifetimes open.
