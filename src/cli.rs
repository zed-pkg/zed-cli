use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::local_registry::{LinkPolicy, LocalRegistryMode};

/// Every user-facing flag can also be set through a `ZED_PKG_*` environment
/// variable, following the flags-2-env convention
/// (github.com/flags-2-env/flags-2-env). Secret-bearing values stay env-only.
#[derive(Debug, Parser)]
#[command(
    name = "zed",
    version,
    about = "zed: the universal package manager backed by the VCS hosts you already use"
)]
pub struct Cli {
    #[command(flatten)]
    pub globals: Globals,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Debug, Args)]
pub struct Globals {
    /// Registry base URL (https://... or file:///... for a local registry)
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_REGISTRY",
        default_value = zed_interfaces::registry::DEFAULT_REGISTRY_URL
    )]
    pub registry: String,

    /// zed home directory (store, cache, credentials); defaults to ~/.zpkg (legacy ~/.zed-pkg is retained when it is the only existing store)
    #[arg(long, global = true, env = "ZED_PKG_HOME")]
    pub home: Option<PathBuf>,

    /// Registry auth token from the environment only; overrides saved credentials.
    /// Secret values are deliberately not CLI options because argv is observable.
    #[arg(skip = std::env::var("ZED_PKG_TOKEN").ok())]
    pub token: Option<String>,

    /// shared-auth base URL; defaults to <registry>/shared-auth
    #[arg(long, global = true, env = "ZED_PKG_AUTH_URL")]
    pub auth_url: Option<String>,

    /// Supabase project URL used for provider login/signup
    #[arg(long, global = true, env = "ZED_PKG_SUPABASE_URL")]
    pub supabase_url: Option<String>,

    /// Supabase publishable/anon key (never a service-role key)
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_SUPABASE_KEY",
        hide_env_values = true
    )]
    pub supabase_key: Option<String>,

    /// Confirm every mutating lifecycle step in a real terminal. A declined
    /// prompt, EOF, or redirected stdin fails closed before that step.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_INTERACTIVE",
        num_args = 0..=1,
        default_missing_value = "true",
        default_value = "false",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub interactive: bool,

    /// Enable Git submodule compatibility for commands that consume Git
    /// transport metadata. `install` synchronizes recursively before package
    /// resolution; `overtake` imports eligible submodules into Zed authority.
    /// Bare means true; use `--git-submodules=false` to override an enabled
    /// environment value.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_GIT_SUBMODULES",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub git_submodules: bool,

    /// Fetch only from the configured registry; never fall back to a mirror.
    ///
    /// Use for a reproducibility audit, where "it installed" and "it installed
    /// from the canonical registry" are different claims and only the second
    /// one is being tested.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_NO_MIRRORS",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub no_mirrors: bool,

    /// Let a mirror answer metadata questions — resolving a range, reading a
    /// version — when the registry cannot, provided the answer carries a
    /// publisher signature that verifies.
    ///
    /// Off by default. Serving a *pinned* artifact from a mirror is safe
    /// without this, because the lockfile digest decides what is acceptable.
    /// Serving metadata is a genuine trust decision, so it is opt-in rather
    /// than something an operator discovers after the fact.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_TRUST_MIRROR_METADATA",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub trust_mirror_metadata: bool,

    /// Public HTTPS origin for guessable R2/CDN objects when the registry host
    /// is down. Overrides the default `https://cdn.zpkg.net`.
    #[arg(long, global = true, env = "ZED_PKG_R2_PUBLIC_BASE")]
    pub r2_public_base: Option<String>,

    /// Public R2 origin spelled as a hostname, full `https://…` URL, or
    /// Cloudflare `pub-<id>` account subdomain (`https://<id>.r2.dev`).
    #[arg(long, global = true, env = "ZED_PKG_R2_PUBLIC_KEY")]
    pub r2_public_key: Option<String>,

    /// Retry public R2 and GitHub when an HTTP registry is unreachable.
    /// Loopback and `file://` registries stay hermetic. Bare means true;
    /// `--source-fallback=false` disables it.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_SOURCE_FALLBACK",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "true",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub source_fallback: bool,

    /// While the registry is down, also accept packages that are not locked,
    /// with the version and hash GitHub reports. Nobody has verified them.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_ALLOW_UNVERIFIED_GITHUB",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub allow_unverified_github: bool,

    /// Run the project's own hooks and conformance checker without asking.
    /// `--allow-project-code=false` never runs them. Without the flag, zed
    /// asks once per project and again when that code changes, and stops if there is no terminal, as in CI.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_ALLOW_PROJECT_CODE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub allow_project_code: Option<bool>,

    /// `host=container` path rewrites applied to local registry entries,
    /// separated by commas. With `-v /Users/me/codes:/work`, pass
    /// `--local-path-map /Users/me/codes=/work` so one shared index serves both
    /// the host and the containers it runs.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_LOCAL_REGISTRY_PATH_MAP",
        value_name = "FROM=TO[,FROM=TO]"
    )]
    pub local_path_map: Option<String>,

    /// How a registered local checkout reaches zed_modules/. `auto` symlinks
    /// from stable media and copies from removable or container mounts.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_LOCAL_LINK_POLICY",
        value_enum,
        value_name = "POLICY"
    )]
    pub local_link_policy: Option<LocalLinkPolicy>,

    /// Treat every local checkout as living on media that will not outlive this
    /// process, so nothing is symlinked. Container image builds set this.
    #[arg(
        long,
        global = true,
        env = "ZED_PKG_LOCAL_REGISTRY_EPHEMERAL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = clap::builder::BoolishValueParser::new(),
        action = clap::ArgAction::Set
    )]
    pub local_ephemeral: bool,
}

/// CLI spelling of [`crate::local_registry::LinkPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LocalLinkPolicy {
    /// Symlink from stable media, copy from removable or container mounts
    Auto,
    /// Always symlink
    Symlink,
    /// Always copy; what a container image build needs
    Copy,
}

impl From<LocalLinkPolicy> for LinkPolicy {
    fn from(value: LocalLinkPolicy) -> Self {
        match value {
            LocalLinkPolicy::Auto => LinkPolicy::Auto,
            LocalLinkPolicy::Symlink => LinkPolicy::Symlink,
            LocalLinkPolicy::Copy => LinkPolicy::Copy,
        }
    }
}

/// Contextual adapters translate zed's universal layout into what a
/// language's toolchain expects, per the "structural translation" goal:
/// the same artifact lands where Node, the JVM, or plain zed_modules/
/// consumers respectively look for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Adapter {
    /// Detect from the project: package.json -> node, pom.xml/build.gradle
    /// -> java, otherwise none
    Auto,
    /// zed_modules/ only
    None,
    /// Additionally link into node_modules/@<org>/<name> for Node resolution
    Node,
    /// Additionally write .zed/classpath listing installed .jar paths for
    /// javac/java -cp and build-tool integration
    Java,
    /// Additionally write .zed/go.work so the Go toolchain sees installed
    /// modules; use with GOWORK="$(pwd)/.zed/go.work"
    Go,
    /// Additionally write .zed/pythonpath; use with
    /// PYTHONPATH="$(cat .zed/pythonpath)"
    Python,
    /// Additionally write .zed/cargo-paths.toml, a `paths = [...]` fragment to
    /// include from .cargo/config.toml (Cargo has no env-var path override)
    Rust,
    /// Additionally write .zed/pub-deps.yaml, path dependencies to merge into
    /// pubspec.yaml (pub has no env-var path override)
    Dart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InstallMode {
    /// Symlink from the global store into zed_modules/ (pnpm-style)
    Symlink,
    /// Copy files out of the store; use inside container image builds so
    /// layers stay self-contained across multi-stage COPYs
    Copy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AuthProvider {
    /// Use Supabase when its project URL and publishable key are configured,
    /// otherwise use shared-auth directly
    Auto,
    /// Authenticate directly against shared-auth's local account authority
    SharedAuth,
    /// Authenticate with Supabase Auth, then exchange into shared-auth while
    /// retaining the Supabase session as the independent fallback authority
    Supabase,
}

/// OCI runtime used by `zed r2g`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ContainerRuntime {
    Docker,
    Podman,
}

impl ContainerRuntime {
    pub fn program(self) -> &'static str {
        match self {
            ContainerRuntime::Docker => "docker",
            ContainerRuntime::Podman => "podman",
        }
    }
}

/// Registry boundary exercised by `zed r2g`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum R2gRegistryMode {
    /// Publish only to a private file:// registry under the r2g workspace.
    Isolated,
    /// Publish to the configured HTTP(S) registry and install it back through
    /// the ordinary client path. This permanently claims that package version
    /// unless the server itself is an intentionally disposable instance.
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
}

impl From<CompletionShell> for clap_complete::Shell {
    fn from(value: CompletionShell) -> Self {
        match value {
            CompletionShell::Bash => clap_complete::Shell::Bash,
            CompletionShell::Zsh => clap_complete::Shell::Zsh,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EnvironmentManagerArg {
    /// Import or verify project-local mise configuration.
    Mise,
    /// Import or verify project-local asdf configuration and Zed-owned provenance.
    Asdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EnvironmentExportManagerArg {
    /// Export deterministic mise TOML from a schema-v2 plan.
    Mise,
    /// Export deterministic Devbox JSON and a Zed-owned receipt.
    Devbox,
    /// Export deterministic Flox manifest TOML and a Zed-owned receipt.
    Flox,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Validate package manifest and lock metadata without network or filesystem mutation
    Validate {
        /// Package manifest to validate. An Atto manifest, such as .atto.pkg.toml,
        /// is checked together with the others in its folder, and so are they
        /// when there is no .zpkg.toml
        #[arg(long, env = "ZED_PKG_VALIDATE_MANIFEST", default_value = ".zpkg.toml")]
        manifest: PathBuf,
        /// Package lockfile to validate when present
        #[arg(long, env = "ZED_PKG_VALIDATE_LOCK", default_value = ".zpkg.lock")]
        lock: PathBuf,
        /// Fail when the lockfile is absent
        #[arg(long, env = "ZED_PKG_VALIDATE_REQUIRE_LOCK")]
        require_lock: bool,
        /// Emit deterministic machine-readable JSON
        #[arg(long, env = "ZED_PKG_VALIDATE_JSON")]
        json: bool,
    },
    /// AttoLang (formerly Oreslang) package import path tools
    #[command(name = "attolang", visible_alias = "oreslang")]
    Attolang {
        #[command(subcommand)]
        cmd: AttolangCmd,
    },
    /// Create a project directory and .zpkg.toml manifest (current directory by default)
    Init {
        /// Project directory to create or initialize. Relative paths are
        /// resolved below the current working directory.
        #[arg(value_name = "PROJECT", env = "ZED_PKG_INIT_PROJECT")]
        project: Option<PathBuf>,
        #[arg(long, env = "ZED_PKG_ORG")]
        org: Option<String>,
        #[arg(long, env = "ZED_PKG_NAME")]
        name: Option<String>,
    },
    /// Add a dependency (@org.project.name, com.example.project.name or org/name, then an optional @semver-req) and install it
    Add { spec: String },
    /// Inspect and exercise the fallback sources for this project's packages
    Mirror {
        #[command(subcommand)]
        cmd: MirrorCmd,
    },
    /// Manage the publisher signing keys that let mirrors serve metadata
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// Remove a dependency
    Remove { spec: String },
    /// Resolve and install dependencies into the selected project
    #[command(alias = "i")]
    Install {
        /// Install the npm packages of package-lock.json into node_modules.
        /// Always frozen. Never runs scripts.
        #[arg(long, env = "ZED_PKG_NPM", conflicts_with_all = ["specs", "cli", "cli_target", "cli_install_mode", "install_mode", "adapter", "allow_build", "allow_native_deps", "allow_install_hooks", "native_manager", "target", "allow_no_manifest", "allow_ecosystem_mismatch", "local_registry"])]
        npm: bool,
        /// Locked manifest to consume. Auto requires one unambiguous ecosystem.
        #[arg(long, env = "ZED_PKG_INSTALL_ECOSYSTEM", value_parser = ["auto", "npm", "rust", "go"], conflicts_with_all = ["npm", "specs", "cli", "cli_target", "cli_install_mode", "install_mode", "adapter", "allow_build", "allow_native_deps", "allow_install_hooks", "native_manager", "target", "allow_no_manifest", "allow_ecosystem_mismatch", "local_registry"])]
        ecosystem: Option<String>,
        /// Build a trusted Rust project binary or a pinned Go command.
        #[arg(long, env = "ZED_PKG_INSTALL_BIN", requires = "ecosystem")]
        install_bin: Option<String>,
        /// Use only verified cached Go archives.
        #[arg(long, env = "ZED_PKG_GO_OFFLINE", requires = "ecosystem")]
        go_offline: bool,
        /// Package specs (`@org.project.name`, `com.example.project.name` or `org/name`, then an optional `@requirement`). When no manifest exists,
        /// these become direct dependencies in a generated consumer manifest
        /// by default. A human-authored manifest is never edited here; use
        /// `zed add` to persist dependencies in an authored project.
        #[arg(value_name = "PACKAGE")]
        specs: Vec<String>,
        /// Install a project-owned CLI runtime. Repeat for multiple tools;
        /// built-in aliases currently include nodejs and python3.
        #[arg(long, value_name = "TOOL", env = "ZED_PKG_CLI", action = clap::ArgAction::Append)]
        cli: Vec<String>,
        /// Exact CLI runtime target used for cross-platform image builds.
        #[arg(long, env = "ZED_PKG_CLI_TARGET")]
        cli_target: Option<String>,
        /// CLI runtimes default to a self-contained project copy so they can
        /// cross OCI stages without Zed's global store.
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_CLI_INSTALL_MODE",
            default_value = "copy"
        )]
        cli_install_mode: InstallMode,
        /// Install exactly what .zpkg.lock pins (package-lock.json in an npm
        /// project); fail on any drift
        #[arg(long, env = "ZED_PKG_FROZEN")]
        frozen: bool,
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_INSTALL_MODE",
            default_value = "symlink"
        )]
        install_mode: InstallMode,
        /// Also link packages where the language ecosystem expects them,
        /// inferred from the project by default (experimental; python
        /// site-packages and deeper maven integration are planned)
        #[arg(long, value_enum, env = "ZED_PKG_ADAPTER", default_value = "auto")]
        adapter: Adapter,
        /// Run dependencies' [build] commands (arbitrary code from the
        /// package author — off by default; builds are cached per
        /// (artifact, platform, command) under ~/.zed-pkg/builds)
        #[arg(
            long,
            env = "ZED_PKG_ALLOW_BUILD",
            num_args = 0..=1,
            default_missing_value = "true",
            default_value = "false",
            value_parser = clap::builder::BoolishValueParser::new(),
            action = clap::ArgAction::Set
        )]
        allow_build: bool,
        /// Install host-native prerequisites declared by packages. This may
        /// invoke an OS package manager and is independent from build-hook
        /// consent.
        #[arg(long, env = "ZED_PKG_ALLOW_NATIVE_DEPS")]
        allow_native_deps: bool,
        /// Run package-authored pre-install and post-install commands in a
        /// writable staging copy. Off by default because hooks are arbitrary
        /// author code.
        #[arg(long, env = "ZED_PKG_ALLOW_INSTALL_HOOKS")]
        allow_install_hooks: bool,
        /// Pin the native package manager selected for the complete dependency
        /// graph (for example apt, apk, brew, or nix). Omitted = detect one
        /// manager supported by every package that declares native deps.
        #[arg(long, env = "ZED_PKG_NATIVE_MANAGER")]
        native_manager: Option<String>,
        /// Which language subtree to take from polyglot dependencies (a repo
        /// shipping e.g. node/, python/, go/). Overrides [install].target;
        /// omitted = infer from the project
        #[arg(long, env = "ZED_PKG_TARGET")]
        target: Option<String>,
        /// Do not create a new .zpkg.toml when installing into a project that
        /// does not have one. The lockfile, integrity checks, materialization,
        /// adapters, frozen policy, and explicitly allowed builds still run.
        #[arg(
            long = "do-not-write-new-manifest",
            visible_aliases = ["allow-no-manifest", "skip-manifest"],
            env = "ZED_PKG_ALLOW_NO_MANIFEST",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            default_value = "false",
            value_parser = clap::builder::BoolishValueParser::new(),
            action = clap::ArgAction::Set
        )]
        allow_no_manifest: bool,
        /// Install single-language packages whose ecosystem this project does
        /// not have (e.g. a -java client into a Node project). Off by default:
        /// the wrong-language package is invisible to the toolchain, so the
        /// mismatch is almost always a mistake worth failing on
        #[arg(long, env = "ZED_PKG_ALLOW_ECOSYSTEM_MISMATCH")]
        allow_ecosystem_mismatch: bool,
        /// How much authority `zed local` registrations have over resolution:
        /// `off` uses the remote registry only, `auto` lets registered local
        /// checkouts satisfy ordinary installs, `prefer` extends that to
        /// `--frozen`, and `only` refuses to reach the network at all
        #[arg(
            long = "local-registry",
            value_enum,
            env = "ZED_PKG_LOCAL_REGISTRY",
            default_value = "auto"
        )]
        local_registry: LocalRegistryMode,
    },
    /// Remove installed dependency trees while retaining .zpkg.toml and
    /// .zpkg.lock so `zed install --frozen` can restore them exactly.
    #[command(alias = "un")]
    Uninstall {
        /// Packages to unmaterialize (`@org.project.name`, `com.example.project.name` or `org/name`). Omit to uninstall all
        /// packages currently pinned by the lockfile.
        #[arg(value_name = "PACKAGE")]
        specs: Vec<String>,
    },
    /// Register local project directories so installs can resolve them from
    /// this filesystem instead of the remote registry.
    Local {
        #[command(subcommand)]
        cmd: LocalCmd,
    },
    /// Import or verify project-local developer-environment configuration.
    Env {
        #[command(subcommand)]
        cmd: EnvCmd,
    },
    /// List, inspect, graph, or execute native schema-v2 project tasks.
    Task {
        /// Project-local schema-v2 environment plan; conventional names are discovered when omitted.
        #[arg(long, env = "ZED_TASK_PLAN")]
        plan: Option<PathBuf>,
        /// Emit stable machine-readable task output.
        #[arg(long, env = "ZED_TASK_JSON")]
        json: bool,
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Generate a completion script from the same typed command model used at runtime
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Run (or warm the build cache for) the [build] steps the locked
    /// dependency graph declares (zed-docs issue #5). Running `zed build` is
    /// itself consent to execute package-author build code, like
    /// `install --allow-build`.
    Build {
        /// Build one locked rust:BIN or go:MODULE/CMD into a fresh output directory.
        #[arg(value_name = "NATIVE", conflicts_with_all = ["force", "allow_native_deps", "allow_install_hooks", "native_manager"])]
        native: Option<String>,
        /// Rebuild even when the build cache already has an entry
        #[arg(long, env = "ZED_PKG_FORCE")]
        force: bool,
        /// Install host-native prerequisites before preparing dependencies.
        #[arg(long, env = "ZED_PKG_ALLOW_NATIVE_DEPS")]
        allow_native_deps: bool,
        /// Run package-authored pre-install and post-install commands.
        #[arg(long, env = "ZED_PKG_ALLOW_INSTALL_HOOKS")]
        allow_install_hooks: bool,
        /// Pin the graph-wide native package manager.
        #[arg(long, env = "ZED_PKG_NATIVE_MANAGER")]
        native_manager: Option<String>,
    },
    /// Execute an installed Rust or Go command in a trusted current directory.
    Exec {
        /// Resolve duplicate names by choosing rust or go.
        #[arg(long, env = "ZED_PKG_EXEC_ECOSYSTEM", value_parser = ["rust", "go"])]
        ecosystem: Option<String>,
        /// A single executable name, without path separators.
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Run an executable a dependency exposes via [bin] (hoisted into
    /// zed_modules/.bin) or any command, with zed_modules/.bin prepended to
    /// PATH — npx-style, no global pollution (zed-docs issue #7)
    Run {
        /// Binary/command name to execute
        command: String,
        /// Arguments passed through to the command
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Garbage-collect the store, build cache, and downloads by last use,
    /// LRU-style (zed-docs issue #7); store entries still referenced by a
    /// live project are always kept
    Gc {
        /// Remove entries not used within this window (e.g. 90d, 2w, 12h)
        #[arg(long, env = "ZED_PKG_GC_OLDER_THAN", default_value = "90d")]
        older_than: String,
        /// Report what would be removed without deleting anything
        #[arg(long, env = "ZED_PKG_GC_DRY_RUN")]
        dry_run: bool,
    },
    /// Search the registry
    Find { query: String },
    /// Print the installed dependency graph as a tree (`npm ls`, `cargo tree`)
    Tree {
        /// Root the tree at one locked package instead of at the project
        #[arg(value_name = "PACKAGE")]
        package: Option<String>,
        /// Levels below the root to print; omit for the whole graph
        #[arg(long, env = "ZED_PKG_TREE_DEPTH")]
        depth: Option<usize>,
        /// Emit deterministic machine-readable output
        #[arg(long, env = "ZED_PKG_TREE_JSON")]
        json: bool,
    },
    /// Explain why a package is installed: every path that reaches it
    /// (`npm explain`, `cargo tree --invert`)
    Why {
        /// Package to explain (`@org.project.name`, `com.example.project.name` or `org/name`)
        #[arg(value_name = "PACKAGE")]
        package: String,
        /// Emit deterministic machine-readable output
        #[arg(long, env = "ZED_PKG_WHY_JSON")]
        json: bool,
    },
    /// List the projects on this computer that use a package, and the version
    /// each one has locked. Works offline.
    Where {
        /// Package to look for, then an optional version or range:
        /// `org/name`, `org/name@=1.2.3`, `org/name@<1.4`
        #[arg(value_name = "PACKAGE")]
        package: String,
        /// Emit machine-readable output
        #[arg(long, env = "ZED_PKG_WHERE_JSON")]
        json: bool,
    },
    /// Build the pruned, deterministic artifact for this package
    Pack {
        #[arg(long, env = "ZED_PKG_PACK_OUT")]
        out: Option<PathBuf>,
    },
    /// Plan a coordinated Zed + native-registry release without credentials or uploads
    Release {
        #[command(subcommand)]
        cmd: ReleaseCmd,
    },
    /// Pack, verify VCS tag provenance, and upload to the registry
    Publish {
        #[arg(long, env = "ZED_PKG_DRY_RUN")]
        dry_run: bool,
        /// Skip the clean-worktree check
        #[arg(long, env = "ZED_PKG_ALLOW_DIRTY")]
        allow_dirty: bool,
        /// Skip tag/commit verification (loud warning; for VCS systems
        /// zed cannot verify yet)
        #[arg(long, env = "ZED_PKG_SKIP_VCS_CHECKS")]
        skip_vcs_checks: bool,
    },
    /// Mark a published version as yanked: hidden from fresh resolution,
    /// still downloadable for existing lockfiles. --undo restores it.
    Yank {
        /// @org.project.name@version, com.example.project.name@version or org/name@version
        spec: String,
        #[arg(long, env = "ZED_PKG_YANK_UNDO")]
        undo: bool,
    },
    /// Roundtrip-test this package the way a consumer would install it:
    /// pack it, publish it to a private file:// registry by default (or the
    /// explicitly configured HTTP(S) registry in server mode), install it into
    /// a mock consumer project, and run `publish.smoke_test` — optionally
    /// inside a fresh OCI container. Named after r2g
    /// (github.com/oresoftware/r2g); `zed test-local` is a compatibility alias.
    #[command(name = "r2g", alias = "test-local")]
    R2g {
        /// Registry boundary to exercise. `isolated` is the safe default.
        /// `server` publishes permanently to the configured HTTP(S) registry.
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_R2G_REGISTRY_MODE",
            default_value = "isolated"
        )]
        registry_mode: R2gRegistryMode,
        /// Run the install + smoke test inside a throwaway OCI container, so
        /// the artifact is exercised in a clean, host-independent environment
        /// (fresh $HOME, distro libraries, no host toolchain leaking in)
        #[arg(long, env = "ZED_PKG_R2G_DOCKER")]
        docker: bool,
        /// Base image for `--docker` (pick one with the runtime your smoke
        /// test needs, e.g. `node:22-slim`, `python:3.12-slim`, `rust:1-slim`)
        #[arg(long, env = "ZED_PKG_R2G_IMAGE", default_value = "debian:stable-slim")]
        image: String,
        /// Container runtime for `--docker`; auto-detected (docker, then
        /// podman) when unset
        #[arg(long, value_enum, env = "ZED_PKG_R2G_RUNTIME")]
        runtime: Option<ContainerRuntime>,
        /// Parent directory for the throwaway consumer project and its
        /// registry/store; defaults to `<zed home>/r2g` (i.e. ~/.zed-pkg/r2g)
        #[arg(long = "r2g-root", env = "ZED_PKG_R2G_ROOT")]
        root: Option<PathBuf>,
        /// Delete the throwaway workspace after a successful run instead of
        /// leaving it in your home dir for inspection. In server mode this
        /// does not delete or yank the version persisted by the registry.
        #[arg(long, env = "ZED_PKG_R2G_CLEAN")]
        clean: bool,
    },
    /// Replace this `zed` binary with the latest GitHub release for your
    /// platform (zed-docs issue #9)
    #[command(name = "self-update", alias = "update")]
    SelfUpdate {
        /// Only report whether an update is available; don't install
        #[arg(long, env = "ZED_PKG_UPDATE_CHECK")]
        check: bool,
        /// Reinstall even if already on the latest version
        #[arg(long, env = "ZED_PKG_UPDATE_FORCE")]
        force: bool,
        /// Skip the SHA256SUMS integrity check (unsafe; local testing only)
        #[arg(long, env = "ZED_PKG_UPDATE_SKIP_CHECKSUM")]
        skip_checksum: bool,
    },
    /// Sign in (same as `zed auth login`)
    #[command(alias = "signin")]
    Login {
        #[arg(long, env = "ZED_PKG_AUTH_EMAIL")]
        email: Option<String>,
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_AUTH_PROVIDER",
            default_value = "auto"
        )]
        provider: AuthProvider,
        #[arg(long, env = "ZED_PKG_AUTH_PASSWORD_STDIN")]
        password_stdin: bool,
    },
    /// Sign up (same as `zed auth signup`)
    #[command(alias = "register")]
    Signup {
        #[arg(long, env = "ZED_PKG_AUTH_EMAIL")]
        email: Option<String>,
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_AUTH_PROVIDER",
            default_value = "auto"
        )]
        provider: AuthProvider,
        #[arg(long, env = "ZED_PKG_AUTH_DISPLAY_NAME")]
        display_name: Option<String>,
        #[arg(long, env = "ZED_PKG_AUTH_PASSWORD_STDIN")]
        password_stdin: bool,
    },
    /// Sign out (same as `zed auth logout` / `zed auth signout`)
    #[command(alias = "signout")]
    Logout,
    /// Human account authentication through shared-auth and Supabase
    Auth {
        #[command(subcommand)]
        cmd: AuthCmd,
    },
    /// Org namespace operations
    Org {
        #[command(subcommand)]
        cmd: OrgCmd,
    },
    /// Global store operations
    Store {
        #[command(subcommand)]
        cmd: StoreCmd,
    },
    /// Download cache operations
    Cache {
        #[command(subcommand)]
        cmd: CacheCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum AttolangCmd {
    /// Use the exact installed Zed store entries through ATTO_HOME/deps
    Deps,
    /// Copy installed Atto libraries into .zed/atto for a portable build
    Vendor,
    /// Plan built-in library sources from a common-source v1 inventory
    Layers {
        inventory: PathBuf,
        #[arg(long, env = "ZED_PKG_ATTOLANG_PROFILE", value_parser = ["core", "alloc", "std", "actor", "alloc+actor", "std+actor"])]
        profile: String,
    },
    /// Export installed AttoLang package paths as ATTO_PATH (or JSON)
    Paths {
        /// Emit a machine-readable object containing env, paths, and value
        #[arg(long, env = "ZED_PKG_ATTOLANG_JSON")]
        json: bool,
    },
    /// Print the environment in which Python, Node.js, Java and Go find the
    /// packages of .atto.foreign.toml
    Foreign {
        /// Emit a JSON object instead of shell commands
        #[arg(long, env = "ZED_PKG_ATTOLANG_JSON")]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum EnvCmd {
    /// Import the supported project-local manager state as an EnvironmentPlan.
    Import {
        #[arg(value_enum)]
        manager: EnvironmentManagerArg,
        /// Project-local manager config; auto-detected only when unambiguous.
        #[arg(long, env = "ZED_PKG_ENV_CONFIG")]
        config: Option<PathBuf>,
        /// Project-local manager lockfile; otherwise derived from the config name.
        #[arg(long, env = "ZED_PKG_ENV_LOCK")]
        lock: Option<PathBuf>,
        /// Require complete locked identities and portable frozen validation.
        #[arg(long, env = "ZED_PKG_FROZEN")]
        frozen: bool,
        /// Emit the normalized EnvironmentPlan as JSON.
        #[arg(long, env = "ZED_PKG_ENV_JSON")]
        json: bool,
    },
    /// Export a schema-v2 EnvironmentPlan to deterministic manager configuration.
    Export {
        #[arg(value_enum)]
        manager: EnvironmentExportManagerArg,
        /// Project-local schema-v2 EnvironmentPlan. Devbox/Flox default to `.zed/environment-plan.json`; mise requires this flag.
        #[arg(long, env = "ZED_PKG_ENV_PLAN")]
        plan: Option<PathBuf>,
        /// Project-local manager output path. Defaults are manager-specific.
        #[arg(long, env = "ZED_PKG_ENV_OUTPUT")]
        output: Option<PathBuf>,
        /// Zed-owned deterministic receipt path for Devbox/Flox export.
        #[arg(long, env = "ZED_PKG_ENV_RECEIPT")]
        receipt: Option<PathBuf>,
        /// Verify that the mise output already equals the deterministic projection.
        #[arg(long, env = "ZED_PKG_ENV_CHECK")]
        check: bool,
        /// Transactionally create/update a Zed-owned mise view.
        #[arg(long, env = "ZED_PKG_ENV_WRITE")]
        write: bool,
        /// Emit a machine-readable export result.
        #[arg(long, env = "ZED_PKG_ENV_JSON")]
        json: bool,
    },
    /// Verify manager config/lock coverage and the normalized plan digest.
    Verify {
        #[arg(value_enum)]
        manager: EnvironmentManagerArg,
        /// Project-local manager config; auto-detected only when unambiguous.
        #[arg(long, env = "ZED_PKG_ENV_CONFIG")]
        config: Option<PathBuf>,
        /// Project-local manager lockfile; otherwise derived from the config name.
        #[arg(long, env = "ZED_PKG_ENV_LOCK")]
        lock: Option<PathBuf>,
        /// Require complete locked identities and portable frozen validation.
        #[arg(long, env = "ZED_PKG_FROZEN")]
        frozen: bool,
        /// Emit a machine-readable verification result.
        #[arg(long, env = "ZED_PKG_ENV_JSON")]
        json: bool,
    },
}

/// Release track. How this becomes a version string is the destination
/// registry's business — npm wants `1.4.0-rc.1` plus a dist-tag, PyPI wants
/// `1.4.0rc1`, Maven wants `1.4.0-RC1` — so the channel is named here and
/// resolved per host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ChannelArg {
    Stable,
    Rc,
    Beta,
    Alpha,
    Nightly,
    Snapshot,
}

impl From<ChannelArg> for zed_interfaces::native_host::ReleaseChannel {
    fn from(value: ChannelArg) -> Self {
        use zed_interfaces::native_host::ReleaseChannel as C;
        match value {
            ChannelArg::Stable => C::Stable,
            ChannelArg::Rc => C::Rc,
            ChannelArg::Beta => C::Beta,
            ChannelArg::Alpha => C::Alpha,
            ChannelArg::Nightly => C::Nightly,
            ChannelArg::Snapshot => C::Snapshot,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum TaskCmd {
    /// List project tasks in deterministic name order.
    List {
        /// Include tasks marked hidden.
        #[arg(long, env = "ZED_TASK_ALL")]
        all: bool,
    },
    /// Show one task's aliases, dependencies, cache policy, and description.
    Info { task: String },
    /// Print the validated task dependency and invocation graph.
    Graph { task: String },
    /// Execute one task and its validated dependency graph.
    Run {
        task: String,
        /// Plan commands and cache decisions without subprocesses or mutation.
        #[arg(long, env = "ZED_TASK_DRY_RUN")]
        dry_run: bool,
        /// Approve an explicit task confirmation requirement.
        #[arg(long, env = "ZED_TASK_YES")]
        yes: bool,
        /// Maximum number of concurrently running task commands.
        #[arg(
            long,
            env = "ZED_TASK_JOBS",
            default_value_t = 1,
            value_parser = crate::task_cli::parse_positive_jobs
        )]
        jobs: usize,
        /// Disable content-verified incremental cache reads and writes.
        #[arg(long, env = "ZED_TASK_NO_CACHE")]
        no_cache: bool,
        /// Arguments are exposed through ZED_TASK_ARGC, ZED_TASK_ARGS_JSON, and ZED_TASK_ARG_<n>.
        #[arg(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ReleaseCmd {
    /// Print the deterministic release set derived from `.zpkg.toml`
    Plan {
        /// Emit machine-readable JSON rather than the human summary
        #[arg(long, env = "ZED_PKG_RELEASE_JSON")]
        json: bool,
        /// Write a new self-contained HTML report without overwriting an existing file
        #[arg(long, env = "ZED_PKG_RELEASE_HTML", conflicts_with = "json")]
        html: Option<PathBuf>,
        /// Release track to resolve every native route against
        #[arg(long, value_enum, env = "ZED_PKG_RELEASE_CHANNEL")]
        channel: Option<ChannelArg>,
        /// Candidate number within a pre-release channel (rc.1, rc.2, ...)
        #[arg(long, default_value_t = 1, env = "ZED_PKG_RELEASE_ITERATION")]
        iteration: u32,
    },
    /// Run fixed, credential-free native package preflight adapters
    Preflight,
    /// Upload every native route to its ecosystem registry over that
    /// registry's own HTTP API
    Publish {
        #[arg(long, value_enum, env = "ZED_PKG_RELEASE_CHANNEL")]
        channel: Option<ChannelArg>,
        #[arg(long, default_value_t = 1, env = "ZED_PKG_RELEASE_ITERATION")]
        iteration: u32,
        /// Print the exact requests, with credentials redacted, and send none
        #[arg(long, env = "ZED_PKG_DRY_RUN")]
        dry_run: bool,
        /// Restrict to one target from `[targets.*]`
        #[arg(long, env = "ZED_PKG_TARGET")]
        target: Option<String>,
    },
    /// List the versions each native route's registry already serves
    Versions {
        /// Restrict to one target from `[targets.*]`
        #[arg(long, env = "ZED_PKG_TARGET")]
        target: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AuthCmd {
    /// Sign in and save a refreshable local session
    #[command(alias = "signin")]
    Login {
        #[arg(long, env = "ZED_PKG_AUTH_EMAIL")]
        email: Option<String>,
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_AUTH_PROVIDER",
            default_value = "auto"
        )]
        provider: AuthProvider,
        /// Read the password as one line from stdin instead of prompting
        #[arg(long, env = "ZED_PKG_AUTH_PASSWORD_STDIN")]
        password_stdin: bool,
    },
    /// Create an account and save its session when immediately confirmed
    #[command(alias = "register")]
    Signup {
        #[arg(long, env = "ZED_PKG_AUTH_EMAIL")]
        email: Option<String>,
        #[arg(
            long,
            value_enum,
            env = "ZED_PKG_AUTH_PROVIDER",
            default_value = "auto"
        )]
        provider: AuthProvider,
        #[arg(long, env = "ZED_PKG_AUTH_DISPLAY_NAME")]
        display_name: Option<String>,
        /// Read the password as one line from stdin instead of prompting
        #[arg(long, env = "ZED_PKG_AUTH_PASSWORD_STDIN")]
        password_stdin: bool,
    },
    /// Revoke remote sessions when possible and always delete local tokens
    #[command(alias = "logout")]
    Signout,
    /// Get a registry token that you allow in the browser, with a passkey or an
    /// authenticator code. It lasts for some days and can only do what you allow
    Web {
        /// What the token may do: upload, yank, claim or read
        #[arg(
            long,
            env = "ZED_PKG_AUTH_SCOPE",
            value_delimiter = ',',
            default_value = "upload,yank"
        )]
        scope: Vec<String>,
        /// Days until the token ends, up to 365
        #[arg(long, env = "ZED_PKG_AUTH_DAYS", default_value_t = 30)]
        days: u32,
        /// Only for this organization, instead of all of yours
        #[arg(long, env = "ZED_PKG_ORG")]
        org: Option<String>,
        /// Name of the token in your list on the website
        #[arg(long, env = "ZED_PKG_NAME")]
        name: Option<String>,
        /// Website of another registry, such as https://app.example.com
        #[arg(long, env = "ZED_PKG_AUTH_SITE")]
        site: Option<String>,
        /// Only print the address, and open no browser
        #[arg(long, env = "ZED_PKG_AUTH_NO_BROWSER")]
        no_browser: bool,
        /// Print the token to stdout and save nothing, to pipe it into a secret store
        #[arg(long, env = "ZED_PKG_AUTH_PRINT_TOKEN")]
        print_token: bool,
    },
    /// Save a legacy opaque registry token
    ImportToken,
    /// Show the locally authenticated identity and token expiry
    Status,
    /// Rotate refresh tokens now
    Refresh,
    /// Print the current access token, refreshing it first when needed
    Token,
}

#[derive(Debug, Subcommand)]
pub enum OrgCmd {
    /// Claim an org namespace on the registry
    Claim { slug: String },
    /// Show the org's audit trail — who published, yanked, or claimed, and
    /// when. Requires an `owner` (or admin) token (zed-docs issue #7)
    Audit {
        slug: String,
        /// Maximum entries to show, newest first (server clamps to 1000)
        #[arg(long, env = "ZED_PKG_AUDIT_LIMIT")]
        limit: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum MirrorCmd {
    /// Show the mirrors that would be tried, in order, for this project
    List {
        /// Emit deterministic machine-readable JSON
        #[arg(
            long,
            env = "ZED_PKG_MIRROR_JSON",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            default_value = "false",
            value_parser = clap::builder::BoolishValueParser::new(),
            action = clap::ArgAction::Set
        )]
        json: bool,
    },
    /// Probe every mirror for every locked package and report what answers
    ///
    /// Run this while things are healthy. A fallback nobody has ever
    /// exercised is a fallback that does not work, and the moment you find
    /// out is the moment you needed it.
    Check {
        /// Check only this package (`@org.project.name`, `com.example.project.name` or `org/name`)
        #[arg(long, value_name = "PACKAGE", env = "ZED_PKG_MIRROR_PACKAGE")]
        package: Option<String>,
        #[arg(
            long,
            env = "ZED_PKG_MIRROR_JSON",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            default_value = "false",
            value_parser = clap::builder::BoolishValueParser::new(),
            action = clap::ArgAction::Set
        )]
        json: bool,
    },
    /// Recover the mirror set from any reachable host, without the registry
    Bootstrap {
        /// Base URL to ask; defaults to every known mirror in turn
        #[arg(long, value_name = "URL", env = "ZED_PKG_MIRROR_BOOTSTRAP_URL")]
        url: Option<String>,
    },
    /// Build a `file://` mirror of everything this project pins
    ///
    /// The output is a complete offline source: point `--registry` or a
    /// `directory` mirror at it and the project installs with no network.
    Sync {
        /// Directory to write. Created if absent; existing artifacts are kept.
        #[arg(long, value_name = "DIR", env = "ZED_PKG_MIRROR_OUTPUT")]
        output: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum KeyCmd {
    /// Create a publisher signing key and print the public half to enroll
    Generate {
        #[arg(long, env = "ZED_PKG_ORG")]
        org: String,
        /// Short stable label for this key, e.g. `acme-2026`
        #[arg(long, value_name = "ID", env = "ZED_PKG_KEY_ID")]
        key_id: String,
    },
    /// List the signing keys this machine holds for an org
    List {
        #[arg(long, env = "ZED_PKG_ORG")]
        org: String,
    },
    /// Print the public half of one key
    Show {
        #[arg(long, env = "ZED_PKG_ORG")]
        org: String,
        #[arg(long, value_name = "ID", env = "ZED_PKG_KEY_ID")]
        key_id: String,
    },
    /// Register the public half. At zpkg.net an owner does it on the website
    Enroll {
        #[arg(long, env = "ZED_PKG_ORG")]
        org: String,
        #[arg(long, value_name = "ID", env = "ZED_PKG_KEY_ID")]
        key_id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum StoreCmd {
    /// Show package count and disk usage
    Status,
    /// Print the store root path
    Path,
    /// Remove store entries no known project references
    Prune,
}

#[derive(Debug, Subcommand)]
pub enum CacheCmd {
    /// Delete all cached artifact downloads
    Clean,
}

/// The shared, machine-wide registry of local project checkouts.
///
/// Entries are identified by canonical filesystem path, not by package name
/// alone, so several checkouts of one package can be registered at once and
/// selected explicitly.
#[derive(Debug, Subcommand)]
pub enum LocalCmd {
    /// Register (or refresh) a project directory containing .zpkg.toml
    Register {
        /// Project directory. Defaults to the current directory.
        #[arg(value_name = "PATH", env = "ZED_PKG_LOCAL_REGISTER_PATH")]
        path: Option<PathBuf>,
        /// Break ties between checkouts of the same package; higher wins
        #[arg(long, env = "ZED_PKG_LOCAL_REGISTER_PRIORITY")]
        priority: Option<i64>,
        /// Register without making the entry selectable yet
        #[arg(long, env = "ZED_PKG_LOCAL_REGISTER_DISABLED")]
        disabled: bool,
        /// How this checkout should reach zed_modules/. Defaults to `auto`,
        /// which copies from removable and container media so the installed
        /// tree survives the volume going away.
        #[arg(long, value_enum, env = "ZED_PKG_LOCAL_REGISTER_LINK")]
        link: Option<LocalLinkPolicy>,
    },
    /// Forget a registration, by path, `org/name`, or entry id
    Unregister {
        #[arg(value_name = "SELECTOR", env = "ZED_PKG_LOCAL_UNREGISTER_SELECTOR")]
        selector: String,
        /// Allow a selector that matches several registrations
        #[arg(long, env = "ZED_PKG_LOCAL_UNREGISTER_ALL")]
        all: bool,
    },
    /// Show every registration and whether it still resolves
    List {
        /// Emit deterministic machine-readable JSON
        #[arg(long, env = "ZED_PKG_LOCAL_LIST_JSON")]
        json: bool,
    },
    /// Make a registration selectable again
    Enable {
        #[arg(value_name = "SELECTOR", env = "ZED_PKG_LOCAL_ENABLE_SELECTOR")]
        selector: String,
        /// Allow a selector that matches several registrations
        #[arg(long, env = "ZED_PKG_LOCAL_ENABLE_ALL")]
        all: bool,
    },
    /// Keep a registration but stop selecting it
    Disable {
        #[arg(value_name = "SELECTOR", env = "ZED_PKG_LOCAL_DISABLE_SELECTOR")]
        selector: String,
        /// Allow a selector that matches several registrations
        #[arg(long, env = "ZED_PKG_LOCAL_DISABLE_ALL")]
        all: bool,
    },
    /// Drop registrations whose directory, manifest, or identity broke
    Prune {
        /// Report what would be dropped without writing the index
        #[arg(long, env = "ZED_PKG_LOCAL_PRUNE_DRY_RUN")]
        dry_run: bool,
    },
    /// Discover and register every project beneath a directory
    Scan {
        /// Directory to walk. Defaults to the current directory.
        #[arg(value_name = "PATH", env = "ZED_PKG_LOCAL_SCAN_PATH")]
        path: Option<PathBuf>,
        /// How deep to descend below the root
        #[arg(long, env = "ZED_PKG_LOCAL_SCAN_MAX_DEPTH", default_value_t = 6)]
        max_depth: usize,
        /// Priority applied to every registration this scan creates
        #[arg(long, env = "ZED_PKG_LOCAL_SCAN_PRIORITY")]
        priority: Option<i64>,
        /// List discovered projects without writing the index
        #[arg(long, env = "ZED_PKG_LOCAL_SCAN_DRY_RUN")]
        dry_run: bool,
    },
    /// Show which local project would satisfy a dependency
    Resolve {
        /// Package to resolve, as `org/name`
        #[arg(value_name = "PACKAGE")]
        package: String,
        /// Version requirement to satisfy
        #[arg(long, env = "ZED_PKG_LOCAL_RESOLVE_REQUIRE", default_value = "*")]
        require: String,
        /// Emit deterministic machine-readable JSON
        #[arg(long, env = "ZED_PKG_LOCAL_RESOLVE_JSON")]
        json: bool,
    },
    /// Print the path of the shared index file
    Path,
    /// Explain this machine's view: index location, container detection, path
    /// mapping, link policy, and every registration's volume and status
    Doctor {
        /// Emit deterministic machine-readable JSON
        #[arg(long, env = "ZED_PKG_LOCAL_DOCTOR_JSON")]
        json: bool,
    },
}

#[cfg(test)]
mod tests {
    /// A secret *value* must never be a CLI option, because argv is readable
    /// by any process on the host. This pins the shape the failure message in
    /// `ops::login` describes: the two drifted apart once, and the message
    /// told operators to pass a `--token` that has never existed.
    ///
    /// Every spelling an argument answers to is checked — its id, its long
    /// name and each alias — since an alias is as observable as the name. The
    /// list is exact rather than a substring match on purpose: `--password-stdin`
    /// is the safe alternative this rule exists to push people toward, and a
    /// substring rule would forbid it.
    #[test]
    fn secret_values_are_not_command_line_options() {
        const FORBIDDEN: [&str; 8] = [
            "token",
            "password",
            "secret",
            "api-token",
            "auth-token",
            "access-token",
            "api-key",
            "private-key",
        ];
        let mut pending = vec![Cli::command()];
        while let Some(current) = pending.pop() {
            for argument in current.get_arguments() {
                let spellings = std::iter::once(argument.get_id().as_str().replace('_', "-"))
                    .chain(argument.get_long().map(str::to_owned))
                    .chain(
                        argument
                            .get_all_aliases()
                            .unwrap_or_default()
                            .into_iter()
                            .map(str::to_owned),
                    );
                for spelling in spellings {
                    assert!(
                        !FORBIDDEN.contains(&spelling.as_str()),
                        "`{spelling}` on `{}` would put a secret value in argv",
                        current.get_name()
                    );
                }
            }
            pending.extend(current.get_subcommands().cloned());
        }
    }

    /// The guidance an operator sees has to name a mechanism that exists.
    #[test]
    fn the_missing_token_message_names_only_real_mechanisms() {
        const OPS: &str = include_str!("ops.rs");
        let message = OPS
            .lines()
            .find(|line| line.contains("no token provided"))
            .expect("login reports a missing token");
        assert!(
            !message.contains("--token"),
            "the message names a flag that does not exist: {message}"
        );
        assert!(message.contains("ZED_PKG_TOKEN"), "{message}");
    }

    use std::collections::BTreeSet;
    use std::path::Path;

    use clap::{CommandFactory, Parser};

    use super::{AuthCmd, Cli, Cmd, EnvCmd, InstallMode, R2gRegistryMode};

    #[test]
    fn flat_and_nested_auth_spellings_dispatch_identically() {
        fn action(words: &[&str]) -> &'static str {
            let cli = Cli::try_parse_from(
                std::iter::once("zed")
                    .chain(words.iter().copied())
                    .chain(["--email", "person@example.com"]),
            )
            .unwrap();
            match cli.cmd {
                Cmd::Login { .. }
                | Cmd::Auth {
                    cmd: AuthCmd::Login { .. },
                } => "login",
                Cmd::Signup { .. }
                | Cmd::Auth {
                    cmd: AuthCmd::Signup { .. },
                } => "signup",
                Cmd::Logout
                | Cmd::Auth {
                    cmd: AuthCmd::Signout,
                } => "logout",
                other => panic!("unexpected auth command: {other:?}"),
            }
        }

        for words in [
            &["login"][..],
            &["signin"],
            &["auth", "login"],
            &["auth", "signin"],
        ] {
            assert_eq!(action(words), "login", "{words:?}");
        }
        for words in [
            &["signup"][..],
            &["register"],
            &["auth", "signup"],
            &["auth", "register"],
        ] {
            assert_eq!(action(words), "signup", "{words:?}");
        }

        fn logout_action(words: &[&str]) -> &'static str {
            let cli =
                Cli::try_parse_from(std::iter::once("zed").chain(words.iter().copied())).unwrap();
            match cli.cmd {
                Cmd::Logout
                | Cmd::Auth {
                    cmd: AuthCmd::Signout,
                } => "logout",
                other => panic!("unexpected logout command: {other:?}"),
            }
        }
        for words in [
            &["logout"][..],
            &["signout"],
            &["auth", "logout"],
            &["auth", "signout"],
        ] {
            assert_eq!(logout_action(words), "logout", "{words:?}");
        }
    }

    #[test]
    fn install_accepts_specs_and_canonical_and_legacy_manifest_spellings() {
        for bypass in [
            "--do-not-write-new-manifest",
            "--allow-no-manifest",
            "--skip-manifest",
        ] {
            let cli = Cli::try_parse_from(["zed", "install", "acme/http-kit@^1", bypass]).unwrap();
            match cli.cmd {
                Cmd::Install {
                    specs,
                    allow_no_manifest,
                    ..
                } => {
                    assert_eq!(specs, ["acme/http-kit@^1"]);
                    assert!(allow_no_manifest);
                }
                other => panic!("unexpected command: {other:?}"),
            }
        }
    }

    #[test]
    fn init_accepts_a_project_directory_and_cli_tools_are_repeatable() {
        let init = Cli::try_parse_from(["zed", "init", "project"]).unwrap();
        assert!(matches!(
            init.cmd,
            Cmd::Init {
                project: Some(ref path),
                ..
            } if path == Path::new("project")
        ));

        let install = Cli::try_parse_from([
            "zed",
            "install",
            "--cli",
            "nodejs",
            "--cli",
            "python3@3.14",
            "--cli-target",
            "x86_64-unknown-linux-gnu",
        ])
        .unwrap();
        assert!(matches!(
            install.cmd,
            Cmd::Install {
                ref cli,
                cli_target: Some(ref target),
                cli_install_mode: InstallMode::Copy,
                ..
            } if cli == &["nodejs", "python3@3.14"]
                && target == "x86_64-unknown-linux-gnu"
        ));
    }

    #[test]
    fn git_submodule_switch_is_global_boolish_and_does_not_consume_specs() {
        for args in [
            ["zed", "--git-submodules", "install", "acme/http-kit@^1"],
            ["zed", "install", "--git-submodules", "acme/http-kit@^1"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(cli.globals.git_submodules, "{args:?}");
            match cli.cmd {
                Cmd::Install { specs, .. } => {
                    assert_eq!(specs, ["acme/http-kit@^1"]);
                }
                other => panic!("unexpected command: {other:?}"),
            }
        }

        let cli = Cli::try_parse_from([
            "zed",
            "install",
            "--git-submodules=false",
            "acme/http-kit@^1",
        ])
        .unwrap();
        assert!(!cli.globals.git_submodules);
        assert!(matches!(cli.cmd, Cmd::Install { .. }));
    }

    #[test]
    fn environment_import_and_verify_are_typed() {
        for manager in ["mise", "asdf"] {
            for action in ["import", "verify"] {
                let cli = Cli::try_parse_from([
                    "zed",
                    "env",
                    action,
                    manager,
                    "--config",
                    if manager == "mise" {
                        "mise.toml"
                    } else {
                        ".tool-versions"
                    },
                    "--lock",
                    if manager == "mise" {
                        "mise.lock"
                    } else {
                        ".zed/asdf.lock.toml"
                    },
                    "--frozen",
                    "--json",
                ])
                .unwrap();
                assert!(matches!(cli.cmd, Cmd::Env { .. }));
            }
        }
    }

    #[test]
    fn environment_export_is_typed_and_preserves_manager_boundaries() {
        for manager in ["mise", "devbox", "flox"] {
            let mut args = vec!["zed", "env", "export", manager, "--json"];
            if manager == "mise" {
                args.extend([
                    "--plan",
                    "zed-env.toml",
                    "--output",
                    ".mise.toml",
                    "--check",
                ]);
            } else {
                args.extend(["--receipt", ".zed/receipt.json"]);
            }
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.cmd, Cmd::Env { .. }));
        }

        assert!(matches!(
            Cli::try_parse_from([
                "zed",
                "env",
                "export",
                "mise",
                "--plan",
                "zed-env.toml",
                "--check",
                "--write",
            ])
            .unwrap()
            .cmd,
            Cmd::Env {
                cmd: EnvCmd::Export {
                    check: true,
                    write: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn task_commands_are_typed_and_reject_zero_concurrency() {
        for args in [
            vec!["zed", "task", "list", "--all"],
            vec!["zed", "task", "--json", "info", "build"],
            vec!["zed", "task", "graph", "build"],
            vec!["zed", "task", "run", "build", "--dry-run", "--jobs", "2"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.cmd, Cmd::Task { .. }));
        }

        let error =
            Cli::try_parse_from(["zed", "task", "run", "build", "--jobs", "0"]).unwrap_err();
        assert!(error.to_string().contains("at least one"));
    }

    #[test]
    fn native_dependency_and_hook_flags_remain_independent() {
        let cli = Cli::try_parse_from([
            "zed",
            "install",
            "--allow-native-deps",
            "--allow-install-hooks",
            "--native-manager",
            "apt",
        ])
        .unwrap();
        match cli.cmd {
            Cmd::Install {
                allow_build,
                allow_native_deps,
                allow_install_hooks,
                native_manager,
                ..
            } => {
                assert!(
                    !allow_build,
                    "native prerequisites must not imply build consent"
                );
                assert!(allow_native_deps);
                assert!(allow_install_hooks);
                assert_eq!(native_manager.as_deref(), Some("apt"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let build = Cli::try_parse_from([
            "zed",
            "build",
            "--allow-native-deps",
            "--allow-install-hooks",
            "--native-manager",
            "nix",
        ])
        .unwrap();
        match build.cmd {
            Cmd::Build {
                native: _,
                force,
                allow_native_deps,
                allow_install_hooks,
                native_manager,
            } => {
                assert!(!force);
                assert!(allow_native_deps);
                assert!(allow_install_hooks);
                assert_eq!(native_manager.as_deref(), Some("nix"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn completion_shells_are_typed_positionals() {
        for shell in ["bash", "zsh"] {
            let cli = Cli::try_parse_from(["zed", "completions", shell]).unwrap();
            assert!(matches!(cli.cmd, Cmd::Completions { .. }));
        }
    }

    #[test]
    fn r2g_registry_mode_is_typed_and_safe_by_default() {
        let default = Cli::try_parse_from(["zed", "r2g"]).unwrap();
        assert!(matches!(
            default.cmd,
            Cmd::R2g {
                registry_mode: R2gRegistryMode::Isolated,
                ..
            }
        ));

        let server = Cli::try_parse_from(["zed", "r2g", "--registry-mode", "server"]).unwrap();
        assert!(matches!(
            server.cmd,
            Cmd::R2g {
                registry_mode: R2gRegistryMode::Server,
                ..
            }
        ));
    }

    /// The flags-2-env convention (github.com/flags-2-env/flags-2-env):
    /// every user-facing option must be settable via a ZED_PKG_* env var.
    #[test]
    fn flags_2_env_convention_holds() {
        let cmd = Cli::command();
        for arg in cmd.get_arguments() {
            let Some(long) = arg.get_long() else { continue };
            if long == "help" || long == "version" {
                continue;
            }
            let env = arg
                .get_env()
                .unwrap_or_else(|| panic!("--{long} lacks an env fallback"))
                .to_string_lossy();
            assert!(
                env.starts_with("ZED_PKG_") || env.starts_with("ZED_TASK_"),
                "--{long} env `{env}` must use a registered ZED_PKG_ or ZED_TASK_ namespace"
            );
        }

        let env_of = |name: &str| {
            Cli::command()
                .get_arguments()
                .find(|a| a.get_long() == Some(name))
                .and_then(|a| a.get_env().map(|e| e.to_string_lossy().to_string()))
        };
        assert_eq!(env_of("registry").as_deref(), Some("ZED_PKG_REGISTRY"));
        assert_eq!(env_of("home").as_deref(), Some("ZED_PKG_HOME"));
        assert_eq!(env_of("token"), None, "bearer token must remain env-only");
        assert_eq!(
            env_of("git-submodules").as_deref(),
            Some("ZED_PKG_GIT_SUBMODULES")
        );
    }

    const REGISTERED_RUNTIME_ENVS: [&str; 6] = [
        "CLASSPATH",
        "COMSPEC",
        "IN_NIX_SHELL",
        "NIX_BUILD_TOP",
        "PYTHONPATH",
        "XDG_CONFIG_HOME",
    ];

    // `.cli-flags.toml` is shared with environment export and dedicated
    // early-dispatched commands (OCI and the hardened self-update provider).
    // These audited entries intentionally are not options on `Cli::command()`.
    // In particular, do NOT add `--yes` or `--no-verify` to that typed
    // parser simply to satisfy this assertion: doing so could silently
    // change update confirmation or checksum-verification policy.
    const NON_CLAP_FLAG_ENVS: [&str; 29] = [
        "CLASSPATH",
        "COMSPEC",
        "IN_NIX_SHELL",
        "NIX_BUILD_TOP",
        "PYTHONPATH",
        "XDG_CONFIG_HOME",
        "ZED_PKG_AUTH_PASSWORD",
        "ZED_PKG_INSTALL_CONCURRENCY",
        "ZED_PKG_LAYOUT_CONFIG",
        "ZED_PKG_MAX_ARTIFACT_BYTES",
        "ZED_PKG_MAX_BINARY_ENTRIES",
        "ZED_PKG_MAX_REGISTRY_BYTES",
        "ZED_PKG_MAX_UNPACKED_BYTES",
        "ZED_PKG_OCI_ALLOW_TAG_REPLACEMENT",
        "ZED_PKG_OCI_ANONYMOUS",
        "ZED_PKG_OCI_CA_FILE",
        "ZED_PKG_OCI_INSECURE_TLS",
        "ZED_PKG_OCI_JSON",
        "ZED_PKG_OCI_ORAS",
        "ZED_PKG_OCI_PASSWORD_STDIN",
        "ZED_PKG_OCI_PLAIN_HTTP",
        "ZED_PKG_OCI_PUSH_JSON",
        "ZED_PKG_OCI_REGISTRY_CONFIG",
        "ZED_PKG_OCI_USERNAME",
        // These are flags on the early-dispatched self-update provider:
        // `oci_command::dispatch` routes directly to `ores-clis-core`.
        "ZED_PKG_UPDATE_NON_INTERACTIVE",
        "ZED_PKG_UPDATE_NO_VERIFY",
        "ZED_PKG_UPDATE_ROLLBACK",
        "ZED_PKG_UPDATE_VERIFY",
        "ZED_PKG_UPDATE_YES",
    ];

    fn is_registered_env(env: &str) -> bool {
        env.starts_with("ZED_PKG_")
            || env.starts_with("ZED_TASK_")
            || REGISTERED_RUNTIME_ENVS.contains(&env)
    }

    /// Walk every command and subcommand, asserting each flag has a
    /// registered Zed or runtime env fallback, and collecting the full set.
    fn collect_flag_envs(cmd: &clap::Command, envs: &mut BTreeSet<String>) {
        for arg in cmd.get_arguments() {
            let Some(long) = arg.get_long() else { continue };
            if long == "help" || long == "version" {
                continue;
            }
            let env = arg
                .get_env()
                .unwrap_or_else(|| {
                    panic!(
                        "--{long} on `{}` lacks a ZED_PKG_* env fallback (flags-2-env)",
                        cmd.get_name()
                    )
                })
                .to_string_lossy()
                .to_string();
            assert!(
                is_registered_env(&env),
                "--{long} env `{env}` must use a registered Zed or runtime namespace"
            );
            envs.insert(env);
        }
        for sub in cmd.get_subcommands() {
            collect_flag_envs(sub, envs);
        }
    }

    #[test]
    fn updater_external_flag_scope_is_explicit_and_conflicting_options_fail() {
        // The public help/completion tree exposes the early-dispatched
        // updater, while the typed Cli parser does not own these options.
        // This is a deliberate security boundary, not a stale flag map.
        let public = crate::completion::root_command();
        let updater = public
            .find_subcommand("self-update")
            .expect("self-update public command");
        let typed = Cli::command();
        let typed_updater = typed
            .find_subcommand("self-update")
            .expect("legacy typed self-update command");

        for (flag, env) in [
            ("non-interactive", "ZED_PKG_UPDATE_NON_INTERACTIVE"),
            ("yes", "ZED_PKG_UPDATE_YES"),
            ("verify", "ZED_PKG_UPDATE_VERIFY"),
            ("no-verify", "ZED_PKG_UPDATE_NO_VERIFY"),
            ("rollback", "ZED_PKG_UPDATE_ROLLBACK"),
        ] {
            assert!(
                updater
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some(flag)),
                "missing early-dispatched updater flag: {flag}"
            );
            assert!(
                !typed_updater
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some(flag)),
                "{flag} must remain owned by the hardened external updater"
            );
            assert!(
                NON_CLAP_FLAG_ENVS.contains(&env),
                "untracked early-dispatched updater flag: {env}"
            );
        }

        assert!(
            crate::completion::root_command()
                .try_get_matches_from(["zed", "self-update", "--verify", "--no-verify"])
                .is_err(),
            "mutually exclusive update verification options must be rejected"
        );
    }

    /// `.cli-flags.toml` is the declarative flags-2-env registry
    /// (github.com/flags-2-env/flags-2-env). It must stay a byte-for-byte
    /// match with what clap actually exposes: every CLI flag is declared, and
    /// nothing declared is stale. This is what keeps `zed r2g`'s flags (and
    /// every other command's) documented and env-addressable.
    #[test]
    fn cli_flags_toml_is_in_sync_with_clap() {
        let doc: toml::Value = toml::from_str(include_str!("../.cli-flags.toml"))
            .expect(".cli-flags.toml must be valid TOML");
        let git_submodules = doc
            .as_table()
            .and_then(|root| root.get("flags"))
            .and_then(toml::Value::as_table)
            .and_then(|flags| flags.get("git_submodules"))
            .and_then(toml::Value::as_table)
            .expect("git_submodules must remain a root/global flags2env entry");
        assert_eq!(
            git_submodules.get("env").and_then(toml::Value::as_str),
            Some("ZED_PKG_GIT_SUBMODULES")
        );
        assert_eq!(
            git_submodules.get("type").and_then(toml::Value::as_str),
            Some("bool")
        );

        fn collect_file_envs(value: &toml::Value, envs: &mut BTreeSet<String>) {
            let Some(table) = value.as_table() else {
                return;
            };
            if let Some(flags) = table.get("flags").and_then(toml::Value::as_table) {
                let mut scope_envs = BTreeSet::new();
                for (name, flag) in flags {
                    let env = flag
                        .get("env")
                        .and_then(toml::Value::as_str)
                        .unwrap_or_else(|| panic!("flag `{name}` is missing `env`"));
                    assert!(
                        is_registered_env(env),
                        "flag --{} env `{env}` must use a registered Zed or runtime namespace",
                        name.replace('_', "-")
                    );
                    assert!(
                        scope_envs.insert(env.to_string()),
                        "duplicate env `{env}` within one .cli-flags.toml flag scope"
                    );
                    envs.insert(env.to_string());
                }
            }
            for child in table.values() {
                collect_file_envs(child, envs);
            }
        }

        let mut file_envs = BTreeSet::new();
        collect_file_envs(&doc, &mut file_envs);

        let mut clap_envs = BTreeSet::new();
        collect_flag_envs(&Cli::command(), &mut clap_envs);

        let missing: Vec<&String> = clap_envs.difference(&file_envs).collect();
        let stale: Vec<&String> = file_envs
            .difference(&clap_envs)
            .filter(|env| !NON_CLAP_FLAG_ENVS.contains(&env.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "flags in the CLI but not declared in .cli-flags.toml: {missing:?}"
        );
        assert!(
            stale.is_empty(),
            "flags declared in .cli-flags.toml but absent from the CLI: {stale:?}"
        );
    }

    /// Every command path the CLI exposes, as space-joined words
    /// (`["install", "org claim", "org audit", ...]`). Aliases are skipped —
    /// the canonical name is what must be documented.
    fn command_paths(cmd: &clap::Command, prefix: &str, out: &mut Vec<String>) {
        for sub in cmd.get_subcommands() {
            let name = sub.get_name();
            if name == "help" {
                continue;
            }
            let path = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix} {name}")
            };
            if sub.get_subcommands().next().is_some() {
                // A group (`org`, `store`): document its leaves, not the group.
                command_paths(sub, &path, out);
            } else {
                out.push(path);
            }
        }
    }

    /// The README's command table is the front door: every shipped command
    /// must appear in it. This repo is developed by several people/sessions
    /// at once, so a command can land with its docs silently missing (that is
    /// exactly how `zed org audit` shipped undocumented). Same idea as the
    /// `.cli-flags.toml` gate above, applied to commands.
    #[test]
    fn readme_documents_every_command() {
        let readme = include_str!("../README.md");
        let mut paths = Vec::new();
        command_paths(&Cli::command(), "", &mut paths);
        assert!(
            paths.len() > 10,
            "command discovery looks broken: {paths:?}"
        );

        let mut undocumented = Vec::new();
        for path in &paths {
            let mut words = path.rsplitn(2, ' ');
            let leaf = words.next().unwrap_or(path);
            let parent = words.next();
            // A leaf is documented either by its own row (`zed org audit`) or
            // by a grouped row that lists it (`zed store status|path|prune`).
            let documented = readme.lines().any(|line| {
                let anchor = match parent {
                    Some(parent) => format!("zed {parent} "),
                    None => "zed ".to_string(),
                };
                line.contains("| `zed ") && line.contains(&anchor) && mentions_word(line, leaf)
            });
            if !documented {
                undocumented.push(path.clone());
            }
        }
        assert!(
            undocumented.is_empty(),
            "commands missing from the README table: {undocumented:?}"
        );
    }

    /// Whole-word match so `zed run` is not satisfied by `zed r2g`, and
    /// `path` in `status\\|path\\|prune` still counts.
    fn mentions_word(haystack: &str, word: &str) -> bool {
        haystack.match_indices(word).any(|(idx, _)| {
            let before = haystack[..idx].chars().next_back();
            let after = haystack[idx + word.len()..].chars().next();
            let boundary = |c: Option<char>| match c {
                None => true,
                Some(c) => !(c.is_ascii_alphanumeric() || c == '-'),
            };
            boundary(before) && boundary(after)
        })
    }
}
