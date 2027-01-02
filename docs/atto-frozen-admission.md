# Experimental Atto frozen registry admission

This Linux-only consumer profile gates the registry graph inside `install_locked`. Ordinary builds leave the gate off. The build operator sets an absolute path at compile time, for example

```sh
ZED_ATTO_RECEIPT_DIR=/opt/atto/policy-7 cargo build --locked --release --bin zed
./target/release/zed install --frozen --install-mode copy
```

Provision that directory independently of the project, keep it immutable and protect its ancestors. It holds the snapshot from [formal verification PR 160](https://github.com/atto-lang/atto-formal-verification/pull/160), including the exact project `.zpkg.lock`, `consumer.plan`, numbered archives and inputs, `proof.apb`, a file named `epoch` containing a positive canonical decimal u32 with optional final LF, and the **combined** verifier executable named `verify-zed-both`. Protect its separately embedded absolute C checker path too. A runtime environment variable cannot activate this profile or change its directory. Verify deployment with a missing-bundle rejection test. Never retry with a weaker binary.

Use only the canonical Zed v1 lock and single-source package subset in that PR. The installer checks the same lock text it parsed against the independently provisioned snapshot before and after replay. It requires a successful process exit and the exact combined model, compiler and C11 result for the parsed package count. It rejects mutable source links, non-frozen resolution and build, native or install-hook permissions. Unsupported profiles reject even if the lock is otherwise valid.

## Limits

The opt-in profile requires copy mode. It compares the extracted package before manifest consumption and the installed module immediately after copying against the digest-checked archive in the snapshot. Both trees must contain only regular, single-link .zpkg.toml and main.atto files with identical bytes. The package root cannot be a symlink. These point-in-time checks assume stable parent directories and no concurrent writers. They do not cover permissions, later mutations or separate adapter outputs. It trusts the local verifier, host, snapshot, lock policy, existing Zed artifact digest checks and store integrity. It does not verify arbitrary user code, imports across packages or general Wasm safety. The Wasm target describes the evidence, not the host installation. No production authorization or revocation mechanism is provided.

Use a clean isolated store and trusted project configuration. Root lifecycle operations, submodule synchronization and other commands such as npm or CLI tool installs are outside this gate and may run earlier or separately. Do not use this build as a sandbox. Enforce any process time and memory limits externally.

Run `cargo test --lib atto_receipt` to exercise the verifier boundary with a test process. Before deployment test an actual frozen restore with the combined verifier, then mutate a transitive receipt and confirm rejection before registry materialization.

The separately provisioned policy directory supplies the two flat files of each projected package. The receipt build verifies the lock before preparing these files in a private temporary directory. A pre-existing cached archive or extracted package must match the policy. A cache miss uses the policy itself. No registry prefetch runs on this path and the ordinary pkg/ extractor is unchanged. Manifestless restore is unsupported in this profile. The receipt establishes model, compiler and C11 agreement for this projection only.
