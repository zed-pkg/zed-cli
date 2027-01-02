use std::ffi::{OsStr, OsString};

use zed_cli::asdf_environment;
use zed_cli::auth;
use zed_cli::cli::EnvCmd;
use zed_cli::cli::{
    AttolangCmd, AuthCmd, CacheCmd, Cli, Cmd, EnvironmentExportManagerArg, EnvironmentManagerArg,
    OrgCmd, ReleaseCmd, StoreCmd, TaskCmd,
};
use zed_cli::cli_tools;
use zed_cli::completion;
use zed_cli::config::Config;
use zed_cli::dev;
use zed_cli::environment;
use zed_cli::environment_export_cli::{self, ExportOptions};
use zed_cli::fetch;
use zed_cli::git_submodules as submodules;
use zed_cli::global;
use zed_cli::graph_export;
use zed_cli::local_cli;
use zed_cli::machine_index;
use zed_cli::managed_install;
use zed_cli::mirror_cmd;
use zed_cli::mise_export::{self, MiseExportMode};
use zed_cli::nix_bundle_write;
use zed_cli::nix_environment_export::ExportManager;
use zed_cli::nix_export_plan;
use zed_cli::oci_command;
use zed_cli::ops;
use zed_cli::preflight;
use zed_cli::r2g::{self, R2gOptions};
use zed_cli::release;
use zed_cli::store::Store;
use zed_cli::task_cli::{self, TaskAction};
use zed_cli::tree;
use zed_cli::update;
use zed_cli::validation;
use zed_cli::web_login;

/// Windows gives the main thread 1 MiB, which building the command tree no
/// longer fits in. Other systems give it 8 MiB.
#[cfg(windows)]
const STACK_SIZE: usize = 8 * 1024 * 1024;

fn main() {
    let args = std::env::args_os().collect::<Vec<_>>();
    zed_cli::cli_model::prepare_environment(&args);
    if let Err(error) = zed_cli::flags::normalize_global_boolean_environment(&args) {
        eprintln!("error: {error:#}");
        std::process::exit(2);
    }
    #[cfg(not(windows))]
    start(args);
    #[cfg(windows)]
    start_with_stack(args);
}

#[cfg(windows)]
fn start_with_stack(args: Vec<OsString>) {
    let finished = std::thread::Builder::new()
        .name("zed".to_string())
        .stack_size(STACK_SIZE)
        .spawn(move || start(args))
        .map(std::thread::JoinHandle::join);
    match finished {
        Ok(Ok(())) => {}
        // The panic has already been printed.
        Ok(Err(_)) => std::process::exit(101),
        Err(error) => {
            eprintln!("error: cannot start: {error}");
            std::process::exit(1);
        }
    }
}

fn start(args: Vec<OsString>) {
    if root_help_requested(&args) {
        if let Err(error) = completion::print_root_help() {
            eprintln!("error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(result) = oci_command::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    let global_requested = args.iter().skip(1).any(|argument| {
        let argument = argument.as_os_str();
        argument == OsStr::new("global") || argument == OsStr::new("--global")
    });
    if global_requested && let Some(result) = global::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = submodules::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = nix_bundle_write::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = nix_export_plan::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = fetch::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = graph_export::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = dev::dispatch(args.clone()) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(result) = zed_cli::external_subcommands::dispatch(args) {
        match result {
            Ok(0) => return,
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("error: {error:#}");
                std::process::exit(1);
            }
        }
    }

    if let Err(error) = zed_cli::flags::apply_cli_flags() {
        eprintln!("error: {error:#}");
        std::process::exit(2);
    }
    let cli = zed_cli::cli_model::parse();
    if let Err(error) = run(cli) {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn root_help_requested(args: &[OsString]) -> bool {
    let mut index = 1;
    while index < args.len() {
        let token = args[index].to_string_lossy();
        if token == "--help" || token == "-h" {
            return true;
        }
        if token == "help" {
            return args
                .iter()
                .skip(index + 1)
                .all(|argument| argument.to_string_lossy().starts_with('-'));
        }
        if root_global_option_takes_value(&token) {
            index += if token.contains('=') { 1 } else { 2 };
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        return false;
    }
    false
}

fn root_global_option_takes_value(token: &str) -> bool {
    const OPTIONS: &[&str] = &[
        "--registry",
        "--home",
        "--auth-url",
        "--supabase-url",
        "--supabase-key",
        "--global-bin-dir",
    ];
    OPTIONS.iter().any(|option| {
        token == *option
            || token
                .strip_prefix(option)
                .is_some_and(|remainder| remainder.starts_with('='))
    })
}

fn native_options(cli: &Cli) -> anyhow::Result<()> {
    anyhow::ensure!(
        !cli.globals.interactive
            && !cli.globals.git_submodules
            && zed_cli::registry::canonical_registry_url(&cli.globals.registry)
                == zed_cli::registry::canonical_registry_url(
                    zed_interfaces::registry::DEFAULT_REGISTRY_URL
                ),
        "native commands require public sources and no interactive or Git mode"
    );
    Ok(())
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    if let Cmd::Exec {
        ecosystem,
        name,
        args,
    } = &cli.cmd
    {
        let status = zed_cli::native_exec::run(&cwd, ecosystem.as_deref(), name, args)?;
        std::process::exit(status.code().unwrap_or(1));
    }
    if let Cmd::Validate {
        manifest,
        lock,
        require_lock,
        json,
    } = &cli.cmd
    {
        // Validation is deliberately dispatched before Config construction,
        // transaction recovery, store access, authentication, or any command
        // that can fetch or mutate project state.
        return validation::run(&cwd, manifest, lock, *require_lock, *json);
    }

    if let Cmd::Add { spec } | Cmd::Remove { spec } = &cli.cmd
        && let Some(package) = spec.strip_prefix("atto:")
    {
        anyhow::ensure!(
            !cli.globals.interactive && !cli.globals.git_submodules,
            "Atto edits require no interactive or Git mode"
        );
        let add = matches!(&cli.cmd, Cmd::Add { .. });
        if let Some((kind, pin)) = package.split_once(':') {
            let cfg = Config::from_globals(&cli.globals)?;
            zed_cli::transaction::configure(&cfg.home)?;
            return zed_cli::ops::edit_atto(&cwd, &cfg, kind, pin, add);
        }
        return zed_cli::project_lock::with_lock(&cwd, "edit unlocked Atto manifest", || {
            zed_cli::native_add::edit_atto(package, add)
        });
    }

    if let Cmd::Add { spec } = &cli.cmd
        && let Some((kind @ ("npm" | "rust" | "go"), package)) = spec.split_once(':')
    {
        native_options(&cli)?;
        return zed_cli::native_add::add(kind, package);
    }
    if let Cmd::Build {
        native: Some(spec), ..
    } = &cli.cmd
    {
        native_options(&cli)?;
        let (kind, name) = spec
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("expected rust:BIN or go:MODULE/CMD"))?;
        anyhow::ensure!(matches!(kind, "rust" | "go"), "unsupported native build");
        return zed_cli::native_install::run(&cwd, kind, Some(name), false);
    }
    if let Cmd::Install {
        npm,
        ecosystem,
        install_bin,
        go_offline,
        ..
    } = &cli.cmd
        && let Some(mode) = ecosystem.as_deref().or_else(|| npm.then_some("npm"))
    {
        native_options(&cli)?;
        return zed_cli::native_install::run(&cwd, mode, install_bin.as_deref(), *go_offline);
    }
    if let Cmd::Install {
        specs,
        cli: tools,
        adapter: zed_cli::cli::Adapter::Auto,
        allow_build: false,
        allow_native_deps: false,
        allow_install_hooks: false,
        native_manager: None,
        target: None,
        frozen,
        ..
    } = &cli.cmd
        && specs.is_empty()
        && tools.is_empty()
        && !cli.globals.interactive
        && !cli.globals.git_submodules
        && zed_cli::native_install::is_plain_npm(&cwd)
    {
        native_options(&cli)?;
        return zed_cli::npm_ci::install_project(*frozen);
    }
    if let Cmd::Attolang { cmd } = &cli.cmd {
        match cmd {
            AttolangCmd::Deps | AttolangCmd::Vendor => {
                let cfg = Config::from_globals(&cli.globals)?;
                zed_cli::transaction::configure(&cfg.home)?;
                return zed_cli::project_atto_dependencies(
                    &cwd,
                    &cfg.home,
                    matches!(cmd, AttolangCmd::Vendor),
                );
            }
            AttolangCmd::Layers { inventory, profile } => {
                return zed_cli::attolang::layers::print_plan(inventory, profile);
            }
            AttolangCmd::Foreign { json } => {
                let environment = zed_cli::foreign::environment(&cwd)?;
                if *json {
                    println!("{}", serde_json::to_string(&environment)?);
                } else {
                    for (name, value) in environment {
                        println!("export {name}='{}'", value.replace('\'', "'\\''"));
                    }
                }
                return Ok(());
            }
            AttolangCmd::Paths { json } => {
                let paths =
                    zed_cli::attolang::installed_paths(&Config::from_globals(&cli.globals)?, &cwd)?;
                // ATTO_PATH takes absolute folders only, so the value still
                // means the same after `cd`.
                let here = std::path::absolute(&cwd)?;
                let folders = paths
                    .iter()
                    .map(|path| zed_cli::attolang::absolute_path(&here, path));
                let value = std::env::join_paths(folders)?
                    .to_string_lossy()
                    .into_owned();
                if *json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "env": "ATTO_PATH",
                            "legacy_env": "ORES_PATHS",
                            "paths": paths,
                            "value": value
                        })
                    );
                } else {
                    println!("{value}");
                }
                return Ok(());
            }
        }
    }

    run_configured(cli, cwd)
}

// Keep the larger command-dispatch frame out of read-only invocations,
// including debug builds on hosts with small main-thread stacks.
#[inline(never)]
fn run_configured(cli: Cli, cwd: std::path::PathBuf) -> anyhow::Result<()> {
    let cfg = Config::from_globals(&cli.globals)?;
    zed_cli::transaction::configure(&cfg.home)?;
    let git_submodules = cli.globals.git_submodules;
    if cwd
        .join(zed_cli::transaction::STAGING_DIR)
        .symlink_metadata()
        .is_ok()
    {
        // Recovery mutates the checkout and must use the same canonical
        // descriptor-lock boundary as every new lifecycle mutation. Unlike the
        // old Store install lock, this also coordinates processes using
        // different ZED_PKG_HOME values without serializing unrelated projects.
        zed_cli::project_lock::with_lock(
            &cwd,
            "recover interrupted Zed project transaction",
            || zed_cli::transaction::recover_pending(&cwd).map(|_| ()),
        )?;
    }
    match cli.cmd {
        Cmd::Attolang { .. } => unreachable!("path export returned before mutable CLI setup"),
        Cmd::Validate { .. } => unreachable!("validation returned before mutable CLI setup"),
        Cmd::Init { project, org, name } => {
            let project = project.unwrap_or_else(|| std::path::PathBuf::from("."));
            let project = if project.is_absolute() {
                project
            } else {
                cwd.join(project)
            };
            std::fs::create_dir_all(&project)?;
            ops::init(&project, org, name, cfg.interactive)
        }
        Cmd::Add { spec } => ops::add(&cwd, &cfg, &spec),
        Cmd::Remove { spec } => ops::remove(&cwd, &cfg, &spec),
        Cmd::Install {
            npm: _,
            ecosystem: _,
            install_bin: _,
            go_offline: _,
            specs,
            cli,
            cli_target,
            cli_install_mode,
            frozen,
            install_mode,
            adapter,
            allow_build,
            allow_native_deps,
            allow_install_hooks,
            native_manager,
            target,
            allow_no_manifest,
            allow_ecosystem_mismatch,
            local_registry,
        } => {
            if !cli.is_empty() {
                anyhow::ensure!(
                    specs.is_empty(),
                    "package operands and --cli tools cannot be mixed in one install; run them as separate deterministic transactions"
                );
                let receipt = cli_tools::install(
                    &cwd,
                    &cfg.home,
                    &cli,
                    cli_target.as_deref(),
                    frozen,
                    cli_install_mode,
                )?;
                println!("{} CLI tool profile {}", receipt.action, receipt.profile);
                println!("lock: {}", receipt.lock);
                println!("lock-sha256: {}", receipt.lock_sha256);
                println!("target: {}", receipt.target);
                println!("bin: {}", receipt.bin);
                for tool in receipt.tools {
                    println!("tool: {tool}");
                }
                return Ok(());
            }
            let sync_git_submodules =
                git_submodules || submodules::manifest_consumes_gitmodules(&cwd)?;
            let permissions = ops::InstallPermissions {
                allow_build,
                allow_native_deps,
                allow_install_hooks,
                native_manager,
                local_registry,
            };
            if sync_git_submodules {
                // Git synchronization mutates the submodule worktrees and must
                // share one descriptor lifetime with manifest/lock resolution,
                // materialization, adapter wiring, and Git-lock finalization.
                // Resolve the superproject first so nested invocations and root
                // invocations converge on one checkout-local ownership path.
                let project = submodules::find_root(&cwd).unwrap_or_else(|| cwd.clone());
                let operation = if frozen {
                    "synchronize Git submodules and restore frozen Zed dependency graph"
                } else {
                    "synchronize Git submodules and install Zed dependency graph"
                };
                let _guard = zed_cli::project_lock::acquire(&project, operation)?;
                // Close the journal-created-between-startup-and-lock window and
                // recover a superproject journal when invoked below the root.
                zed_cli::transaction::recover_pending(&project)?;
                submodules::sync(&project)?;
                managed_install::install_with_permissions(
                    &project,
                    &cfg,
                    &specs,
                    frozen,
                    install_mode,
                    adapter,
                    &permissions,
                    target.as_deref(),
                    allow_no_manifest,
                    allow_ecosystem_mismatch,
                )
                .map(|_| ())
            } else {
                managed_install::install_with_permissions(
                    &cwd,
                    &cfg,
                    &specs,
                    frozen,
                    install_mode,
                    adapter,
                    &permissions,
                    target.as_deref(),
                    allow_no_manifest,
                    allow_ecosystem_mismatch,
                )
                .map(|_| ())
            }
        }
        Cmd::Uninstall { specs } => ops::uninstall(&cwd, &cfg, &specs),
        Cmd::Local { cmd } => local_cli::dispatch(&cwd, &cfg, cmd),
        Cmd::Env { cmd } => match cmd {
            EnvCmd::Import {
                manager,
                config,
                lock,
                frozen,
                json,
            } => match manager {
                EnvironmentManagerArg::Mise => {
                    let imported =
                        environment::import_mise(&cwd, config.as_deref(), lock.as_deref(), frozen)?;
                    environment::print_import(&imported, json)
                }
                EnvironmentManagerArg::Asdf => {
                    let imported = asdf_environment::import_asdf(
                        &cwd,
                        config.as_deref(),
                        lock.as_deref(),
                        frozen,
                    )?;
                    asdf_environment::print_import(&imported, json)
                }
            },
            EnvCmd::Export {
                manager,
                plan,
                output,
                receipt,
                check,
                write,
                json,
            } => match manager {
                EnvironmentExportManagerArg::Mise => {
                    if check && write {
                        anyhow::bail!(
                            "the arguments '--check' and '--write' cannot be used together"
                        );
                    }
                    if receipt.is_some() {
                        anyhow::bail!("--receipt is supported only for Devbox and Flox export");
                    }
                    let Some(plan) = plan else {
                        anyhow::bail!("mise export requires --plan PATH");
                    };
                    let output = output.unwrap_or_else(|| std::path::PathBuf::from(".mise.toml"));
                    let mode = if check {
                        MiseExportMode::Check
                    } else if write {
                        MiseExportMode::Write
                    } else {
                        MiseExportMode::Print
                    };
                    let exported = mise_export::export_mise(&cwd, &plan, &output, mode)?;
                    mise_export::print_export(&exported, json)
                }
                EnvironmentExportManagerArg::Devbox | EnvironmentExportManagerArg::Flox => {
                    if check || write {
                        anyhow::bail!("--check and --write are supported only for mise export");
                    }
                    let manager = match manager {
                        EnvironmentExportManagerArg::Devbox => ExportManager::Devbox,
                        EnvironmentExportManagerArg::Flox => ExportManager::Flox,
                        EnvironmentExportManagerArg::Mise => unreachable!(),
                    };
                    environment_export_cli::execute(
                        &cwd,
                        manager,
                        ExportOptions {
                            plan,
                            output,
                            receipt,
                            json,
                        },
                    )
                }
            },
            EnvCmd::Verify {
                manager,
                config,
                lock,
                frozen,
                json,
            } => match manager {
                EnvironmentManagerArg::Mise => {
                    let imported =
                        environment::import_mise(&cwd, config.as_deref(), lock.as_deref(), frozen)?;
                    environment::print_verification(&imported, json)
                }
                EnvironmentManagerArg::Asdf => {
                    let imported = asdf_environment::import_asdf(
                        &cwd,
                        config.as_deref(),
                        lock.as_deref(),
                        frozen,
                    )?;
                    asdf_environment::print_verification(&imported, json)
                }
            },
        },
        Cmd::Task { plan, json, cmd } => {
            let action = match cmd {
                TaskCmd::List { all } => TaskAction::List { all },
                TaskCmd::Info { task } => TaskAction::Info { task },
                TaskCmd::Graph { task } => TaskAction::Graph { task },
                TaskCmd::Run {
                    task,
                    dry_run,
                    yes,
                    jobs,
                    no_cache,
                    args,
                } => TaskAction::Run {
                    task,
                    dry_run,
                    yes,
                    jobs,
                    no_cache,
                    args,
                },
            };
            task_cli::execute(&cwd, plan.as_deref(), json, action)
        }
        Cmd::Completions { shell } => {
            completion::print(shell.into());
            Ok(())
        }
        Cmd::Build {
            native: _,
            force,
            allow_native_deps,
            allow_install_hooks,
            native_manager,
        } => ops::build_cmd(
            &cwd,
            &cfg,
            force,
            allow_native_deps,
            allow_install_hooks,
            native_manager.as_deref(),
        ),
        Cmd::Exec { .. } => unreachable!("exec returned before mutable CLI setup"),
        Cmd::Run { command, args } => match ops::run(&cwd, &command, &args) {
            Ok(code) => std::process::exit(code),
            Err(error) => Err(error),
        },
        Cmd::Gc {
            older_than,
            dry_run,
        } => ops::gc(&cfg, &older_than, dry_run),
        Cmd::Find { query } => ops::find(&cfg, &query),
        Cmd::Tree {
            package,
            depth,
            json,
        } => tree::tree(&cwd, package.as_deref(), depth, json),
        Cmd::Why { package, json } => tree::why(&cwd, &package, json),
        Cmd::Where { package, json } => machine_index::print_where(&cfg, &package, json),
        Cmd::Pack { out } => ops::pack_cmd(&cwd, out.as_deref()).map(|_| ()),
        Cmd::Release { cmd } => match cmd {
            ReleaseCmd::Plan {
                json,
                html,
                channel,
                iteration,
            } => release::plan_with_report(
                &cwd,
                json,
                channel.map(Into::into),
                iteration,
                html.as_deref(),
            ),
            ReleaseCmd::Preflight => preflight::preflight(&cwd),
            ReleaseCmd::Publish {
                channel,
                iteration,
                dry_run,
                target,
            } => release::publish(
                &cwd,
                channel.map(Into::into),
                iteration,
                dry_run,
                target.as_deref(),
            ),
            ReleaseCmd::Versions { target } => release::versions(&cwd, target.as_deref()),
        },
        Cmd::Publish {
            dry_run,
            allow_dirty,
            skip_vcs_checks,
        } => {
            managed_install::ensure_publishable(&cwd)?;
            ops::publish(&cwd, &cfg, dry_run, allow_dirty, skip_vcs_checks)
        }
        Cmd::Yank { spec, undo } => ops::yank(&cfg, &spec, undo),
        Cmd::R2g {
            registry_mode,
            docker,
            image,
            runtime,
            root,
            clean,
        } => r2g::run(
            &cwd,
            &cfg,
            &R2gOptions {
                registry_mode,
                docker,
                image,
                runtime,
                root,
                clean,
            },
        ),
        Cmd::SelfUpdate {
            check,
            force,
            skip_checksum,
        } => update::self_update(env!("CARGO_PKG_VERSION"), check, force, skip_checksum),
        Cmd::Login {
            email,
            provider,
            password_stdin,
        } => auth::login(&cfg, email.as_deref(), provider, password_stdin),
        Cmd::Signup {
            email,
            provider,
            display_name,
            password_stdin,
        } => auth::signup(
            &cfg,
            email.as_deref(),
            provider,
            display_name.as_deref(),
            password_stdin,
        ),
        Cmd::Logout => auth::signout(&cfg),
        Cmd::Auth { cmd } => match cmd {
            AuthCmd::Login {
                email,
                provider,
                password_stdin,
            } => auth::login(&cfg, email.as_deref(), provider, password_stdin),
            AuthCmd::Signup {
                email,
                provider,
                display_name,
                password_stdin,
            } => auth::signup(
                &cfg,
                email.as_deref(),
                provider,
                display_name.as_deref(),
                password_stdin,
            ),
            AuthCmd::Signout => auth::signout(&cfg),
            AuthCmd::Web {
                scope,
                days,
                org,
                name,
                site,
                no_browser,
                print_token,
            } => web_login::login(
                &cfg,
                site.as_deref(),
                &web_login::Asked {
                    name: name.unwrap_or_else(|| format!("zed on {}", std::env::consts::OS)),
                    org,
                    scopes: scope,
                    days,
                },
                web_login::Options {
                    open_browser: !no_browser,
                    print_token,
                },
                |line| eprintln!("{line}"),
            )
            .map(|token| token.iter().for_each(|token| println!("{token}"))),
            AuthCmd::ImportToken => ops::login(&cfg),
            AuthCmd::Status => auth::status(&cfg),
            AuthCmd::Refresh => auth::refresh(&cfg),
            AuthCmd::Token => auth::print_token(&cfg),
        },
        Cmd::Org { cmd } => match cmd {
            OrgCmd::Claim { slug } => ops::org_claim(&cfg, &slug),
            OrgCmd::Audit { slug, limit } => ops::org_audit(&cfg, &slug, limit),
        },
        Cmd::Mirror { cmd } => mirror_cmd::run_mirror(&cwd, &cfg, cmd),
        Cmd::Key { cmd } => mirror_cmd::run_key(&cfg, cmd),
        Cmd::Store { cmd } => match cmd {
            StoreCmd::Status => ops::store_status(&cfg),
            StoreCmd::Path => {
                println!("{}", Store::new(&cfg.home).root().display());
                Ok(())
            }
            StoreCmd::Prune => ops::store_prune(&cfg),
        },
        Cmd::Cache { cmd } => match cmd {
            CacheCmd::Clean => ops::cache_clean(&cfg),
        },
    }
}
