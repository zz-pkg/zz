mod cli;
mod commands;
mod spinner;
mod upgrade;

use anyhow::{Context, Result};
use clap::Parser;
use cli::{CacheAction, Cli, Commands, ConfigAction};
use compact_str::CompactString;
use serde_json::{Map, Value};
use spinner::{BOLD, CYAN, GRAY, GREEN, LiveSpinner, MAGENTA, RED, RESET, YELLOW, format_duration};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use zz_core::{CachedResolution, PackageId, PackageSpec, ResolutionCache};
use zz_lockfile::{LockfileData, read_lockfile, write_lockfile};
use zz_registry::RegistryClient;
use zz_resolver::{ResolutionGraph, Resolver};
use zz_scripts::{
    collect_blocked_scripts, run_lifecycle_scripts, run_trusted_subset, write_blocked_list,
};
use zz_store::{ContentStore, MaterializeProgress};

/// How long a cached `(name, range) -> version` resolution may be reused
/// before it is refreshed from the registry. Used by the store fast path when
/// no lockfile is present. Override with `ZZ_RESOLUTION_TTL` (seconds).
const DEFAULT_RESOLUTION_TTL_SECS: u64 = 600;

fn resolution_ttl() -> Duration {
    let secs = env::var("ZZ_RESOLUTION_TTL")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_RESOLUTION_TTL_SECS);
    Duration::from_secs(secs)
}

#[tokio::main]
async fn main() {
    let command = Cli::parse().command;
    let check_updates = !is_ci_env()
        && env::var_os("ZZ_NO_UPDATE_CHECK").is_none()
        && !matches!(
            command,
            Commands::Upgrade
                | Commands::Install { offline: true, .. }
                | Commands::Install { silent: true, .. }
                | Commands::Audit { json: true }
                | Commands::Lockfile { json: true }
        );
    let update = check_updates.then(|| tokio::spawn(upgrade::available_update()));

    run_command(command).await;

    if let Some(update) = update
        && let Ok(Some(version)) = update.await
    {
        eprintln!("ZZ {version} is available. Run `zz upgrade` to update.");
    }
}

async fn run_command(command: Commands) {
    match command {
        Commands::Upgrade => {
            if let Err(err) = upgrade::run().await {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Install {
            packages,
            dev,
            global,
            registry,
            concurrency,
            ignore_scripts,
            force,
            frozen_lockfile,
            production,
            offline,
            silent,
        } => {
            if global {
                if let Err(err) =
                    run_global_install(&packages, registry.as_deref(), concurrency).await
                {
                    eprintln!("{RED}Error:{RESET} {err:#}");
                    std::process::exit(1);
                }
                return;
            }
            let start = Instant::now();
            let spinner = if silent {
                LiveSpinner::start_silent("Checking lockfile")
            } else {
                LiveSpinner::start("Checking lockfile")
            };

            match run_install(
                &packages,
                dev,
                registry.as_deref(),
                concurrency,
                ignore_scripts,
                force,
                frozen_lockfile,
                production,
                offline,
                &spinner,
            )
            .await
            {
                Ok(summary) => {
                    let elapsed = format_duration(start.elapsed());
                    let pkg_word = if summary.total_packages == 1 {
                        "package"
                    } else {
                        "packages"
                    };

                    let status_msg = if summary.already_up_to_date {
                        format!(
                            "{GREEN}✔{RESET} Already up to date ({BOLD}{}{RESET} {pkg_word}) {GRAY}in {elapsed}{RESET}",
                            summary.total_packages
                        )
                    } else {
                        let cache_note = if summary.from_lockfile {
                            format!(" {GRAY}(cached){RESET}")
                        } else {
                            String::new()
                        };
                        format!(
                            "{GREEN}✔{RESET} Installed {BOLD}{}{RESET} {pkg_word}{cache_note} {GRAY}in {elapsed}{RESET}",
                            summary.total_packages
                        )
                    };

                    if silent {
                        spinner.finish("").await;
                    } else {
                        spinner.finish(&status_msg).await;
                        if !summary.already_up_to_date {
                            for (name, version) in summary.added_roots {
                                let tag = if dev {
                                    format!("{MAGENTA}dev{RESET} ")
                                } else {
                                    String::new()
                                };
                                println!("  {GREEN}+{RESET} {tag}{name}{GRAY}@{version}{RESET}");
                            }
                        }
                        if !summary.blocked_scripts.is_empty() {
                            println!(
                                "\n{YELLOW}⚠{RESET} {} install script(s) were blocked for security reasons.",
                                summary.blocked_scripts.len()
                            );
                            println!(
                                "  Run {BOLD}zz trust{RESET} to see which packages were blocked and choose which ones to run."
                            );
                        }
                        if is_ci_env() && !summary.already_up_to_date {
                            println!("\n# CI Lockfile Summary (zz.lockb)");
                            let _ = run_lockfile(false);
                        }
                    }
                }
                Err(err) => {
                    let elapsed = format_duration(start.elapsed());
                    spinner
                        .finish(&format!(
                            "{RED}✖{RESET} Install failed {GRAY}after {elapsed}{RESET}"
                        ))
                        .await;
                    eprintln!("{RED}Error:{RESET} {err:#}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Run { script, args } => {
            if let Err(err) = run_package_script(&script, &args) {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Remove { packages, global } => {
            let res = if global {
                run_global_remove(&packages)
            } else {
                run_remove(&packages)
            };
            if let Err(err) = res {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Init { yes } => {
            if let Err(err) = run_init(yes) {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Lockfile { json } => {
            if let Err(err) = run_lockfile(json) {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::X { package, args } => {
            if let Err(err) = run_x(&package, &args).await {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Create { template, args } => {
            if let Err(err) = commands::create::run_create(&template, &args, |pkg, a| async move {
                run_x(&pkg, &a).await
            })
            .await
            {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Publish {
            tag,
            access,
            dry_run,
        } => {
            if let Err(err) = commands::publish::run_publish(&tag, &access, dry_run).await {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Audit { json } => {
            if let Err(err) = commands::audit::run_audit(json).await {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Trust { packages } => {
            if let Err(err) = run_trust(&packages).await {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Cache { action } => {
            if let Err(err) = run_cache(action) {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::Config { action } => {
            if let Err(err) = run_config(action) {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
        Commands::External(args) => {
            if let Err(err) = run_external(&args) {
                eprintln!("{RED}Error:{RESET} {err:#}");
                std::process::exit(1);
            }
        }
    }
}

struct InstallSummary {
    total_packages: usize,
    added_roots: Vec<(CompactString, CompactString)>,
    from_lockfile: bool,
    already_up_to_date: bool,
    blocked_scripts: Vec<String>,
}

async fn run_install(
    raw_packages: &[String],
    is_dev: bool,
    registry_override: Option<&str>,
    concurrency: usize,
    ignore_scripts: bool,
    force: bool,
    frozen_lockfile: bool,
    production: bool,
    offline: bool,
    spinner: &LiveSpinner,
) -> Result<InstallSummary> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let mut config = zz_core::ZZConfig::load(&cwd);
    if let Some(reg) = registry_override {
        config.registry = CompactString::new(reg.trim_end_matches('/'));
    }
    let registry_url = config.registry.as_str();
    let effective_ignore_scripts = ignore_scripts || config.ignore_scripts;

    let pkg_json_path = cwd.join("package.json");
    let lockfile_path = cwd.join("zz.lockb");
    let state_path = cwd.join("node_modules").join(".zz").join("state.bin");

    let mut cli_specs: Vec<PackageSpec> = raw_packages
        .iter()
        .map(|s| PackageSpec::parse(s))
        .collect::<Result<_, _>>()?;

    let mut existing_specs = read_specs_from_package_json_filtered(&pkg_json_path, production);
    let workspaces = discover_workspaces(&cwd, production);
    let workspace_names: std::collections::HashSet<CompactString> =
        workspaces.iter().map(|(n, _, _)| n.clone()).collect();

    for (_, _, ws_specs) in &workspaces {
        for s in ws_specs {
            if !s.range.starts_with("workspace:") && !workspace_names.contains(&s.name) {
                if !existing_specs.iter().any(|e| e.name == s.name) {
                    existing_specs.push(s.clone());
                }
            }
        }
    }
    existing_specs
        .retain(|s| !s.range.starts_with("workspace:") && !workspace_names.contains(&s.name));

    let mut all_specs = existing_specs.clone();
    for spec in &mut cli_specs {
        if let Some(existing) = existing_specs.iter().find(|s| s.name == spec.name) {
            if spec.range == "latest" && !force {
                spec.range = existing.range.clone();
            }
        }
        if let Some(pos) = all_specs.iter().position(|s| s.name == spec.name) {
            all_specs[pos] = spec.clone();
        } else {
            all_specs.push(spec.clone());
        }
    }

    if cli_specs.is_empty() {
        cli_specs = all_specs.clone();
    }

    let spec_pairs: Vec<(CompactString, CompactString)> = all_specs
        .iter()
        .map(|s| (s.name.clone(), s.range.clone()))
        .collect();

    let store = Arc::new(open_store(&config)?);
    let resolution_cache = Arc::new(ResolutionCache::for_registry(store.root(), registry_url));

    if !force && !spec_pairs.is_empty() && lockfile_path.exists() {
        if let Ok(locked) = read_lockfile(&lockfile_path) {
            if locked.matches_specs(&spec_pairs) {
                let total_packages = locked.packages.len();
                let up_to_date = matches!(
                    (fs::read(&lockfile_path), fs::read(&state_path)),
                    (Ok(lock_bytes), Ok(state_bytes)) if lock_bytes == state_bytes
                );

                if up_to_date {
                    let graph = locked.into_graph();
                    // Seed the store fast path if its cache was cleaned, so a
                    // later install without zz.lockb still works offline.
                    if !resolution_cache.dir().exists() {
                        populate_resolution_cache(&resolution_cache, &spec_pairs, &graph);
                    }
                    let trusted = read_trusted_dependencies(&pkg_json_path);
                    let blocked_scripts = if effective_ignore_scripts {
                        Vec::new()
                    } else {
                        let blocked = collect_blocked_scripts(&graph, &cwd, &trusted);
                        write_blocked_list(&cwd, &blocked);
                        blocked
                    };
                    return Ok(InstallSummary {
                        total_packages,
                        added_roots: Vec::new(),
                        from_lockfile: true,
                        already_up_to_date: true,
                        blocked_scripts,
                    });
                }

                let graph = locked.into_graph();
                populate_resolution_cache(&resolution_cache, &spec_pairs, &graph);

                spinner.update("Linking from store", &format!("{total_packages} packages"));
                store
                    .materialize_graph_with_progress(
                        None,
                        registry_url,
                        &graph,
                        &cwd,
                        concurrency,
                        offline,
                        store_progress_cb(spinner),
                    )
                    .await?;
                link_workspaces(&cwd, &workspaces);

                if let Ok(lock_bytes) = fs::read(&lockfile_path) {
                    let _ = fs::write(&state_path, lock_bytes);
                }

                let trusted = read_trusted_dependencies(&pkg_json_path);
                let mut blocked_scripts = Vec::new();
                if !effective_ignore_scripts && !graph.packages.is_empty() {
                    let res = run_lifecycle_scripts(&graph, &cwd, &trusted, |stage, id| {
                        spinner.update(&format!("Running {stage}"), &id.to_string());
                    })
                    .await?;
                    blocked_scripts = res.blocked;
                }

                let added_roots = collect_added_roots(&cli_specs, &graph);
                return Ok(InstallSummary {
                    total_packages,
                    added_roots,
                    from_lockfile: true,
                    already_up_to_date: false,
                    blocked_scripts,
                });
            }
        }
    }

    if frozen_lockfile && !spec_pairs.is_empty() {
        anyhow::bail!("zz.lockb is missing or out of sync with package.json (--frozen-lockfile)");
    }

    if all_specs.is_empty() {
        return Ok(InstallSummary {
            total_packages: 0,
            added_roots: Vec::new(),
            from_lockfile: false,
            already_up_to_date: true,
            blocked_scripts: Vec::new(),
        });
    }

    spinner.update("Resolving dependencies", "");

    // Even without a lockfile, prefer resolutions we already have in the
    // store. This makes repeated installs (or installs after deleting the
    // lockfile) a pure local operation as long as the cached entries are
    // fresh, and falls back to the registry only for cache misses.
    let cache_max_age = Some(if force {
        Duration::ZERO
    } else {
        resolution_ttl()
    });

    let registry = Arc::new(RegistryClient::from_config(config.clone())?);
    let resolver = Arc::new(Resolver::new(Arc::clone(&registry)).with_resolution_cache(
        Arc::clone(&resolution_cache),
        cache_max_age,
        offline,
    ));

    let debug_timing = std::env::var_os("ZZ_DEBUG_TIMING").is_some();
    let resolve_start = Instant::now();
    let resolve_done = Arc::new(AtomicUsize::new(0));
    let resolver_updater = spinner.updater();
    let graph = resolver
        .resolve_with_progress(&all_specs, move |id: &PackageId| {
            let n = resolve_done.fetch_add(1, Ordering::Relaxed) + 1;
            resolver_updater.update(&format!("Resolving ({n})"), &id.to_string());
        })
        .await?;
    if debug_timing {
        eprintln!(
            "resolve timing: {:.3}s for {} packages",
            resolve_start.elapsed().as_secs_f64(),
            graph.packages.len()
        );
    }

    if !graph.packages.is_empty() {
        spinner.update(
            "Linking from store",
            &format!("{} packages", graph.packages.len()),
        );
        let materialize_start = Instant::now();
        store
            .materialize_graph_with_progress(
                Some(&registry),
                registry_url,
                &graph,
                &cwd,
                concurrency,
                offline,
                store_progress_cb(spinner),
            )
            .await?;
        if debug_timing {
            eprintln!(
                "materialize timing: {:.3}s",
                materialize_start.elapsed().as_secs_f64()
            );
        }
    }
    link_workspaces(&cwd, &workspaces);

    let saved_ranges: Vec<(CompactString, CompactString)> = all_specs
        .iter()
        .map(|s| {
            let range = if s.range == "latest" {
                graph
                    .root_packages
                    .get(&s.name)
                    .map(|id| CompactString::new(format!("^{}", id.version)))
                    .unwrap_or_else(|| s.range.clone())
            } else {
                s.range.clone()
            };
            (s.name.clone(), range)
        })
        .collect();

    // Also remember the ranges that will be written to package.json (e.g.
    // `latest` becomes `^1.2.3`), so the next lockfile-less install hits the
    // store fast path immediately.
    for (name, range) in &saved_ranges {
        if let Some(id) = graph.root_packages.get(name) {
            if let Some(pkg) = graph.packages.get(id) {
                resolution_cache.put(name, range, pkg);
            }
        }
    }

    if !graph.packages.is_empty() {
        spinner.update("Writing", "zz.lockb");
        let lock_data = LockfileData::from_graph(&saved_ranges, &graph);
        write_lockfile(&lockfile_path, &lock_data)?;
        if let Ok(lock_bytes) = fs::read(&lockfile_path) {
            let _ = fs::write(&state_path, lock_bytes);
        }
    }

    if !raw_packages.is_empty() && pkg_json_path.exists() {
        spinner.update("Updating", "package.json");
        update_package_json(&pkg_json_path, &cli_specs, &graph, is_dev)?;
    }

    let trusted = read_trusted_dependencies(&pkg_json_path);
    let mut blocked_scripts = Vec::new();
    if !effective_ignore_scripts && !graph.packages.is_empty() {
        let res = run_lifecycle_scripts(&graph, &cwd, &trusted, |stage, id| {
            spinner.update(&format!("Running {stage}"), &id.to_string());
        })
        .await?;
        blocked_scripts = res.blocked;
    }

    let added_roots = collect_added_roots(&cli_specs, &graph);

    Ok(InstallSummary {
        total_packages: graph.packages.len(),
        added_roots,
        from_lockfile: false,
        already_up_to_date: false,
        blocked_scripts,
    })
}

/// Seed the store's resolution cache from a lockfile so a later install
/// without `zz.lockb` can still resolve entirely from the local store.
fn populate_resolution_cache(
    cache: &ResolutionCache,
    root_specs: &[(CompactString, CompactString)],
    graph: &ResolutionGraph,
) {
    for (name, range) in root_specs {
        if let Some(id) = graph.root_packages.get(name) {
            if let Some(pkg) = graph.packages.get(id) {
                if !cache_matches_package(cache, name, range, id) {
                    cache.put(name, range, pkg);
                }
            }
        }
    }

    for pkg in graph.packages.values() {
        for (dep_name, dep_range) in &pkg.dependencies {
            let candidates: Vec<_> = graph
                .packages
                .values()
                .filter(|candidate| candidate.id.name == *dep_name)
                .filter(|candidate| version_satisfies(&candidate.id.version, dep_range))
                .collect();
            match candidates.as_slice() {
                // Not present in the graph: a platform-filtered optional
                // dependency. Remember that so a later offline install skips
                // it instead of failing.
                [] => {
                    if cache.get(dep_name, dep_range, None).is_none() {
                        cache.put_filtered(dep_name, dep_range);
                    }
                }
                // If the range is ambiguous (for example `^1.0.0` with both
                // 1.2.0 and 1.3.0 in the graph), leave it uncached and let
                // the resolver fill it in on the next online install.
                [only] if !cache_matches_package(cache, dep_name, dep_range, &only.id) => {
                    cache.put(dep_name, dep_range, only);
                }
                _ => {}
            }
        }
    }
}

fn cache_matches_package(cache: &ResolutionCache, name: &str, range: &str, id: &PackageId) -> bool {
    matches!(
        cache.get(name, range, None),
        Some(CachedResolution::Package(pkg)) if pkg.id == *id
    )
}

fn version_satisfies(version: &str, range: &str) -> bool {
    let Ok(parsed_range) = node_semver::Range::parse(range) else {
        // Dist tags and non-semver ranges cannot be checked here.
        return true;
    };
    node_semver::Version::parse(version)
        .map(|v| parsed_range.satisfies(&v))
        .unwrap_or(false)
}

fn open_store(config: &zz_core::ZZConfig) -> Result<ContentStore> {
    Ok(match &config.cache_dir {
        Some(dir) => ContentStore::open(dir)?,
        None => ContentStore::open_default()?,
    })
}

fn store_progress_cb(
    spinner: &LiveSpinner,
) -> impl Fn(&MaterializeProgress<'_>) + Send + Sync + 'static {
    let updater = spinner.updater();
    move |progress: &MaterializeProgress<'_>| {
        updater.update(
            &format!("{} {}/{}", progress.stage, progress.done, progress.total),
            &progress.id.to_string(),
        );
    }
}

fn collect_added_roots(
    specs: &[PackageSpec],
    graph: &ResolutionGraph,
) -> Vec<(CompactString, CompactString)> {
    let mut added_roots = Vec::new();
    for spec in specs {
        if let Some(pkg_id) = graph.root_packages.get(&spec.name) {
            added_roots.push((pkg_id.name.clone(), pkg_id.version.clone()));
        }
    }
    added_roots
}

fn read_specs_from_package_json_filtered(path: &Path, production: bool) -> Vec<PackageSpec> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };

    let mut specs = Vec::new();
    let fields: &[&str] = if production {
        &["dependencies"]
    } else {
        &["dependencies", "devDependencies"]
    };
    for field in fields {
        if let Some(obj) = val.get(*field).and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(range) = v.as_str() {
                    specs.push(PackageSpec {
                        name: CompactString::new(k),
                        range: CompactString::new(range),
                    });
                }
            }
        }
    }
    specs
}

fn update_package_json(
    path: &Path,
    installed_specs: &[PackageSpec],
    graph: &ResolutionGraph,
    is_dev: bool,
) -> Result<()> {
    let raw = fs::read_to_string(path)?;
    let mut root: Value = serde_json::from_str(&raw)?;
    let field = if is_dev {
        "devDependencies"
    } else {
        "dependencies"
    };

    if let Some(obj) = root.as_object_mut() {
        let deps_val = obj
            .entry(field)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(deps_map) = deps_val.as_object_mut() {
            for spec in installed_specs {
                if let Some(pkg_id) = graph.root_packages.get(&spec.name) {
                    let save_range = if spec.range == "latest" {
                        format!("^{}", pkg_id.version)
                    } else {
                        spec.range.to_string()
                    };
                    deps_map.insert(spec.name.to_string(), Value::String(save_range));
                }
            }
        }
    }

    let formatted = serde_json::to_string_pretty(&root)? + "\n";
    fs::write(path, formatted)?;
    Ok(())
}

fn run_package_script(script_name: &str, extra_args: &[String]) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let pkg_json_path = cwd.join("package.json");
    let raw = fs::read_to_string(&pkg_json_path)
        .with_context(|| format!("failed to read {}", pkg_json_path.display()))?;
    let root: Value = serde_json::from_str(&raw)?;
    let scripts = root
        .get("scripts")
        .and_then(|v| v.as_object())
        .ok_or_else(|| anyhow::anyhow!("no \"scripts\" field in package.json"))?;

    let main_cmd = scripts
        .get(script_name)
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("script \"{script_name}\" not found in package.json"))?;

    let bin_dir = cwd.join("node_modules").join(".bin");
    let path_env = match env::var_os("PATH") {
        Some(existing) => {
            let mut paths = vec![bin_dir];
            paths.extend(env::split_paths(&existing));
            env::join_paths(paths)?
        }
        None => env::join_paths([bin_dir])?,
    };

    let pre_name = format!("pre{script_name}");
    if let Some(pre_cmd) = scripts.get(&pre_name).and_then(|v| v.as_str()) {
        exec_shell_script(&cwd, &path_env, pre_cmd, &[])?;
    }

    exec_shell_script(&cwd, &path_env, main_cmd, extra_args)?;

    let post_name = format!("post{script_name}");
    if let Some(post_cmd) = scripts.get(&post_name).and_then(|v| v.as_str()) {
        exec_shell_script(&cwd, &path_env, post_cmd, &[])?;
    }

    Ok(())
}

fn exec_shell_script(
    cwd: &Path,
    path_env: &std::ffi::OsStr,
    cmd_str: &str,
    extra_args: &[String],
) -> Result<()> {
    let full_cmd = if extra_args.is_empty() {
        cmd_str.to_string()
    } else {
        format!("{cmd_str} {}", extra_args.join(" "))
    };
    println!("{GRAY}$ {full_cmd}{RESET}");

    #[cfg(unix)]
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&full_cmd)
        .current_dir(cwd)
        .env("PATH", path_env)
        .status()?;

    #[cfg(windows)]
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .arg(&full_cmd)
        .current_dir(cwd)
        .env("PATH", path_env)
        .status()?;

    if !status.success() {
        anyhow::bail!("script exited with status {}", status);
    }
    Ok(())
}

fn run_remove(packages: &[String]) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let pkg_json_path = cwd.join("package.json");
    let raw = fs::read_to_string(&pkg_json_path)
        .with_context(|| format!("failed to read {}", pkg_json_path.display()))?;
    let mut root: Value = serde_json::from_str(&raw)?;

    let mut removed = Vec::new();
    for pkg in packages {
        let mut found = false;
        for field in ["dependencies", "devDependencies", "optionalDependencies"] {
            if let Some(obj) = root.get_mut(field).and_then(|v| v.as_object_mut()) {
                if obj.remove(pkg).is_some() {
                    found = true;
                }
            }
        }
        if found {
            let link_path = pkg
                .split('/')
                .fold(cwd.join("node_modules"), |acc, part| acc.join(part));
            let _ = fs::remove_dir_all(&link_path);
            let _ = fs::remove_file(&link_path);
            removed.push(pkg.as_str());
        }
    }

    if removed.is_empty() {
        println!("{GRAY}No matching packages found in package.json{RESET}");
        return Ok(());
    }

    let content = serde_json::to_string_pretty(&root)?;
    fs::write(&pkg_json_path, format!("{content}\n"))?;

    let lockfile_path = cwd.join("zz.lockb");
    let state_path = cwd.join("node_modules").join(".zz").join("state.bin");
    if lockfile_path.exists() {
        if let Ok(locked) = read_lockfile(&lockfile_path) {
            let mut graph = locked.into_graph();
            let remaining_specs = read_specs_from_package_json_filtered(&pkg_json_path, false);
            let remaining_names: HashSet<CompactString> =
                remaining_specs.iter().map(|s| s.name.clone()).collect();
            graph
                .root_packages
                .retain(|name, _| remaining_names.contains(name));

            let mut reachable: HashSet<PackageId> = HashSet::new();
            let mut queue: std::collections::VecDeque<PackageId> =
                graph.root_packages.values().cloned().collect();
            while let Some(id) = queue.pop_front() {
                if !reachable.insert(id.clone()) {
                    continue;
                }
                if let Some(pkg) = graph.packages.get(&id) {
                    for dep_name in pkg.dependencies.keys() {
                        if let Some(dep_id) = graph
                            .packages
                            .keys()
                            .filter(|k| &k.name == dep_name)
                            .max_by(|a, b| a.version.cmp(&b.version))
                            .cloned()
                        {
                            if !reachable.contains(&dep_id) {
                                queue.push_back(dep_id);
                            }
                        }
                    }
                }
            }

            let virtual_store = cwd.join("node_modules").join(".zz");
            let mut pruned_count = 0usize;
            graph.packages.retain(|id, _| {
                if reachable.contains(id) {
                    true
                } else {
                    let dir_name = format!("{}@{}", id.name.replace('/', "+"), id.version);
                    let _ = fs::remove_dir_all(virtual_store.join(dir_name));
                    pruned_count += 1;
                    false
                }
            });

            let saved_ranges: Vec<(CompactString, CompactString)> = remaining_specs
                .iter()
                .map(|s| (s.name.clone(), s.range.clone()))
                .collect();
            let new_lock = LockfileData::from_graph(&saved_ranges, &graph);
            if write_lockfile(&lockfile_path, &new_lock).is_ok() {
                if let Ok(bytes) = fs::read(&lockfile_path) {
                    let _ = fs::write(&state_path, bytes);
                }
            }
            if pruned_count > 0 {
                println!(
                    "  {GRAY}Pruned {pruned_count} transitive package(s) from lockfile and node_modules{RESET}"
                );
            }
        }
    } else {
        let _ = fs::remove_file(&state_path);
    }

    for pkg in removed {
        println!("  {RED}-{RESET} {pkg}");
    }
    Ok(())
}

fn run_cache(action: CacheAction) -> Result<()> {
    let cwd = env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let config = zz_core::ZZConfig::load(&cwd);
    let store = match &config.cache_dir {
        Some(dir) => ContentStore::open(dir)?,
        None => ContentStore::open_default()?,
    };
    match action {
        CacheAction::Dir => {
            println!("{}", store.root().display());
        }
        CacheAction::Clean => {
            store.clear()?;
            println!(
                "{GREEN}✔{RESET} Cleared cache at {}",
                store.root().display()
            );
        }
    }
    Ok(())
}

fn run_config(action: ConfigAction) -> Result<()> {
    let cwd = env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let config = zz_core::ZZConfig::load(&cwd);
    match action {
        ConfigAction::List => {
            println!("registry = {}", config.registry);
            println!("ignore-scripts = {}", config.ignore_scripts);
            println!("strict-ssl = {}", config.strict_ssl);
            if let Some(dir) = &config.cache_dir {
                println!("cache = {}", dir.display());
            }
            for (scope, reg) in &config.scoped_registries {
                println!("{scope}:registry = {reg}");
            }
        }
        ConfigAction::Get { key } => match key.as_str() {
            "registry" => println!("{}", config.registry),
            "ignore-scripts" => println!("{}", config.ignore_scripts),
            "strict-ssl" => println!("{}", config.strict_ssl),
            "cache" | "store-dir" => {
                if let Some(dir) = &config.cache_dir {
                    println!("{}", dir.display());
                }
            }
            other => {
                if let Some(scope) = other.strip_suffix(":registry") {
                    if let Some(reg) = config.scoped_registries.get(scope) {
                        println!("{reg}");
                    }
                }
            }
        },
    }
    Ok(())
}

fn run_external(args: &[String]) -> Result<()> {
    let Some((name, rest)) = args.split_first() else {
        anyhow::bail!("no command or script specified");
    };

    let cwd = env::current_dir().context("failed to read current working directory")?;
    let pkg_json_path = cwd.join("package.json");

    if let Ok(raw) = fs::read_to_string(&pkg_json_path) {
        if let Ok(root) = serde_json::from_str::<Value>(&raw) {
            if root
                .get("scripts")
                .and_then(|v| v.as_object())
                .is_some_and(|s| s.contains_key(name.as_str()))
            {
                return run_package_script(name, rest);
            }
        }
    }

    let bin_dir = cwd.join("node_modules").join(".bin");
    let bin_path = bin_dir.join(name);
    if bin_path.exists() {
        let path_env = match env::var_os("PATH") {
            Some(existing) => {
                let mut paths = vec![bin_dir];
                paths.extend(env::split_paths(&existing));
                env::join_paths(paths)?
            }
            None => env::join_paths([bin_dir])?,
        };
        let status = std::process::Command::new(&bin_path)
            .args(rest)
            .current_dir(&cwd)
            .env("PATH", path_env)
            .status()?;
        if !status.success() {
            anyhow::bail!("{} exited with status {}", name, status);
        }
        return Ok(());
    }

    anyhow::bail!("unknown command, script, or bin \"{name}\"");
}

fn is_ci_env() -> bool {
    [
        "CI",
        "GITHUB_ACTIONS",
        "GITLAB_CI",
        "CIRCLECI",
        "TRAVIS",
        "BUILDKITE",
    ]
    .iter()
    .any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty() && v != "false" && v != "0"))
}

fn run_init(yes: bool) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let pkg_json_path = cwd.join("package.json");
    if pkg_json_path.exists() {
        anyhow::bail!("package.json already exists in {}", cwd.display());
    }

    let default_name = cwd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("my-package")
        .to_lowercase()
        .replace(' ', "-");

    let (name, version, main, license) = if yes {
        (
            default_name,
            "1.0.0".to_string(),
            "index.js".to_string(),
            "ISC".to_string(),
        )
    } else {
        use std::io::{self, Write};
        let prompt = |label: &str, default: &str| -> Result<String> {
            print!("{label} ({default}): ");
            io::stdout().flush()?;
            let mut input = String::new();
            io::stdin().read_line(&mut input)?;
            let trimmed = input.trim();
            Ok(if trimmed.is_empty() {
                default.to_string()
            } else {
                trimmed.to_string()
            })
        };
        (
            prompt("package name", &default_name)?,
            prompt("version", "1.0.0")?,
            prompt("entry point", "index.js")?,
            prompt("license", "ISC")?,
        )
    };

    let pkg = serde_json::json!({
        "name": name,
        "version": version,
        "main": main,
        "scripts": {
            "test": "echo \"Error: no test specified\" && exit 1"
        },
        "license": license
    });

    let formatted = serde_json::to_string_pretty(&pkg)? + "\n";
    fs::write(&pkg_json_path, formatted)?;
    println!("{GREEN}✔{RESET} Created {}", pkg_json_path.display());
    Ok(())
}

fn run_lockfile(json: bool) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let lockfile_path = cwd.join("zz.lockb");
    if !lockfile_path.exists() {
        anyhow::bail!("no zz.lockb found in {}", cwd.display());
    }
    let locked = read_lockfile(&lockfile_path)?;

    if json {
        let packages_json: Vec<Value> = locked
            .packages
            .iter()
            .map(|p| {
                let deps: serde_json::Map<String, Value> = p
                    .dependencies
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                serde_json::json!({
                    "name": p.name,
                    "version": p.version,
                    "tarball": p.tarball_url,
                    "integrity": p.integrity,
                    "dependencies": deps,
                })
            })
            .collect();
        let out = serde_json::json!({
            "packages": packages_json,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    println!("# zz.lockb ({} packages)", locked.packages.len());
    for pkg in &locked.packages {
        println!("{}@{}:", pkg.name, pkg.version);
        println!("  resolved \"{}\"", pkg.tarball_url);
        if let Some(integrity) = &pkg.integrity {
            println!("  integrity {integrity}");
        }
        if !pkg.dependencies.is_empty() {
            println!("  dependencies:");
            for (dep_name, dep_range) in &pkg.dependencies {
                println!("    {dep_name} \"{dep_range}\"");
            }
        }
    }
    Ok(())
}

fn zz_home_dir() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| anyhow::anyhow!("could not determine home directory"))?;
    Ok(std::path::PathBuf::from(home).join(".zz"))
}

async fn run_x(package: &str, args: &[String]) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let config = zz_core::ZZConfig::load(&cwd);
    let spec = PackageSpec::parse(package)?;

    let registry = Arc::new(RegistryClient::from_config(config.clone())?);
    let resolver = Arc::new(Resolver::new(Arc::clone(&registry)));
    let graph = resolver.resolve(std::slice::from_ref(&spec)).await?;

    let root_id = graph
        .root_packages
        .get(&spec.name)
        .or_else(|| graph.root_packages.values().next())
        .ok_or_else(|| anyhow::anyhow!("failed to resolve package {package}"))?
        .clone();

    let x_dir = zz_home_dir()?.join("x").join(format!(
        "{}@{}",
        root_id.name.replace('/', "+"),
        root_id.version
    ));
    let store = Arc::new(match &config.cache_dir {
        Some(dir) => ContentStore::open(dir)?,
        None => ContentStore::open_default()?,
    });
    store
        .materialize_graph(
            Some(&registry),
            config.registry.as_str(),
            &graph,
            &x_dir,
            32,
            false,
        )
        .await?;

    let bin_dir = x_dir.join("node_modules").join(".bin");
    let bin_name = root_id.name.rsplit('/').next().unwrap_or(&root_id.name);
    let bin_path = bin_dir.join(bin_name);
    let exec_target = if bin_path.exists() {
        bin_path
    } else if let Ok(mut entries) = fs::read_dir(&bin_dir) {
        entries
            .find_map(|e| e.ok().map(|ent| ent.path()))
            .ok_or_else(|| anyhow::anyhow!("package {} has no executable bin", root_id))?
    } else {
        anyhow::bail!("package {} has no executable bin", root_id);
    };

    let path_env = match env::var_os("PATH") {
        Some(existing) => {
            let mut paths = vec![bin_dir];
            paths.extend(env::split_paths(&existing));
            env::join_paths(paths)?
        }
        None => env::join_paths([bin_dir])?,
    };

    let status = std::process::Command::new(&exec_target)
        .args(args)
        .current_dir(&cwd)
        .env("PATH", path_env)
        .status()?;
    if !status.success() {
        anyhow::bail!("{} exited with status {}", bin_name, status);
    }
    Ok(())
}

async fn run_global_install(
    raw_packages: &[String],
    registry_override: Option<&str>,
    concurrency: usize,
) -> Result<()> {
    if raw_packages.is_empty() {
        anyhow::bail!("specify at least one package to install globally with -g");
    }
    let cwd = env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let mut config = zz_core::ZZConfig::load(&cwd);
    if let Some(reg) = registry_override {
        config.registry = CompactString::new(reg.trim_end_matches('/'));
    }

    let specs: Vec<PackageSpec> = raw_packages
        .iter()
        .map(|s| PackageSpec::parse(s))
        .collect::<Result<_, _>>()?;

    let zz_home = zz_home_dir()?;
    let global_dir = zz_home.join("global");
    let global_bin = zz_home.join("bin");
    fs::create_dir_all(&global_dir)?;
    fs::create_dir_all(&global_bin)?;

    let registry = Arc::new(RegistryClient::from_config(config.clone())?);
    let resolver = Arc::new(Resolver::new(Arc::clone(&registry)));
    let graph = resolver.resolve(&specs).await?;

    let store = Arc::new(match &config.cache_dir {
        Some(dir) => ContentStore::open(dir)?,
        None => ContentStore::open_default()?,
    });
    store
        .materialize_graph(
            Some(&registry),
            config.registry.as_str(),
            &graph,
            &global_dir,
            concurrency,
            false,
        )
        .await?;

    let local_bin_dir = global_dir.join("node_modules").join(".bin");
    if let Ok(entries) = fs::read_dir(&local_bin_dir) {
        for entry in entries.flatten() {
            let dest = global_bin.join(entry.file_name());
            let _ = fs::remove_file(&dest);
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(entry.path(), &dest);
            #[cfg(windows)]
            let _ = std::os::windows::fs::symlink_file(entry.path(), &dest);
        }
    }

    for (name, id) in &graph.root_packages {
        println!(
            "  {GREEN}+{RESET} {name}{GRAY}@{}{RESET} (global)",
            id.version
        );
    }
    println!(
        "{GRAY}Global binaries linked in {}{RESET}",
        global_bin.display()
    );
    Ok(())
}

fn run_global_remove(packages: &[String]) -> Result<()> {
    let zz_home = zz_home_dir()?;
    let global_nm = zz_home.join("global").join("node_modules");
    for pkg in packages {
        let link_path = pkg.split('/').fold(global_nm.clone(), |acc, p| acc.join(p));
        let _ = fs::remove_dir_all(&link_path);
        let _ = fs::remove_file(&link_path);
        println!("  {RED}-{RESET} {pkg} (global)");
    }
    Ok(())
}

fn discover_workspaces(
    root: &Path,
    production: bool,
) -> Vec<(CompactString, std::path::PathBuf, Vec<PackageSpec>)> {
    let pkg_json_path = root.join("package.json");
    let Ok(bytes) = fs::read(&pkg_json_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };

    let patterns: Vec<&str> = match val.get("workspaces") {
        Some(Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str()).collect(),
        Some(Value::Object(obj)) => obj
            .get("packages")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default(),
        _ => return Vec::new(),
    };

    let mut result = Vec::new();
    for pat in patterns {
        let clean = pat.trim_end_matches('/');
        if let Some(prefix) = clean.strip_suffix("/*") {
            let parent = root.join(prefix);
            if let Ok(entries) = fs::read_dir(&parent) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if let Some((name, specs)) = read_workspace_member(&path, production) {
                            result.push((name, path, specs));
                        }
                    }
                }
            }
        } else {
            let path = root.join(clean);
            if path.is_dir() {
                if let Some((name, specs)) = read_workspace_member(&path, production) {
                    result.push((name, path, specs));
                }
            }
        }
    }
    result
}

fn read_workspace_member(
    dir: &Path,
    production: bool,
) -> Option<(CompactString, Vec<PackageSpec>)> {
    let pkg_path = dir.join("package.json");
    let bytes = fs::read(&pkg_path).ok()?;
    let val = serde_json::from_slice::<Value>(&bytes).ok()?;
    let name = val.get("name")?.as_str()?;
    let specs = read_specs_from_package_json_filtered(&pkg_path, production);
    Some((CompactString::new(name), specs))
}

fn link_workspaces(
    root: &Path,
    workspaces: &[(CompactString, std::path::PathBuf, Vec<PackageSpec>)],
) {
    if workspaces.is_empty() {
        return;
    }
    let nm = root.join("node_modules");
    let _ = fs::create_dir_all(&nm);
    for (name, target_dir, _) in workspaces {
        let link_path = name.split('/').fold(nm.clone(), |acc, p| acc.join(p));
        if let Some(parent) = link_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_dir_all(&link_path);
        let _ = fs::remove_file(&link_path);
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(target_dir, &link_path);
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(target_dir, &link_path);
    }
}

fn read_trusted_dependencies(pkg_json_path: &Path) -> std::collections::HashSet<String> {
    let mut set = std::collections::HashSet::new();
    if let Ok(bytes) = fs::read(pkg_json_path) {
        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(arr) = val.get("trustedDependencies").and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        set.insert(s.to_string());
                    }
                }
            }
        }
    }
    set
}

fn write_trusted_dependencies(pkg_json_path: &Path, names: &[String]) -> Result<()> {
    let raw = fs::read_to_string(pkg_json_path)
        .with_context(|| format!("failed to read {}", pkg_json_path.display()))?;
    let mut root: Value = serde_json::from_str(&raw)?;
    let Some(obj) = root.as_object_mut() else {
        anyhow::bail!("package.json is not a JSON object");
    };
    let arr = obj
        .entry("trustedDependencies")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("\"trustedDependencies\" must be an array"))?;
    for name in names {
        if !arr.iter().any(|v| v.as_str() == Some(name.as_str())) {
            arr.push(Value::String(name.clone()));
        }
    }
    fs::write(pkg_json_path, serde_json::to_string_pretty(&root)? + "\n")?;
    Ok(())
}

async fn run_trust(raw_packages: &[String]) -> Result<()> {
    use std::io::{self, Write};
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let pkg_json_path = cwd.join("package.json");
    let lockfile_path = cwd.join("zz.lockb");

    if !lockfile_path.exists() {
        anyhow::bail!(
            "no zz.lockb found in {}; run `zz install` first",
            cwd.display()
        );
    }

    let locked = read_lockfile(&lockfile_path)?;
    let graph = locked.into_graph();
    let trusted = read_trusted_dependencies(&pkg_json_path);
    let blocked = collect_blocked_scripts(&graph, &cwd, &trusted);

    if blocked.is_empty() {
        println!("{GREEN}✔{RESET} No blocked install scripts found.");
        return Ok(());
    }

    println!(
        "{BOLD}Install scripts are blocked unless a package is listed in the `trustedDependencies` field of package.json.{RESET}\n"
    );
    println!("{BOLD}Blocked packages:{RESET}");
    for (idx, name) in blocked.iter().enumerate() {
        println!("  {GRAY}[{}]{RESET} {name}", idx + 1);
    }

    let selected: Vec<String> = if !raw_packages.is_empty() {
        let requested: Vec<String> = raw_packages.to_vec();
        let unknown: Vec<&String> = requested
            .iter()
            .filter(|name| !blocked.contains(name))
            .collect();
        for name in &unknown {
            eprintln!("{YELLOW}warning:{RESET} {name} is not in the blocked list");
        }
        requested
            .into_iter()
            .filter(|name| blocked.contains(name))
            .collect()
    } else {
        print!(
            "\nSelect packages to trust and run (e.g. {BOLD}1,3{RESET}, {BOLD}all{RESET}, or {BOLD}none{RESET}): "
        );
        io::stdout().flush()?;

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let trimmed = input.trim();

        if trimmed.eq_ignore_ascii_case("all") || trimmed == "*" {
            blocked.clone()
        } else if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            Vec::new()
        } else {
            trimmed
                .split([',', ' ', '\t'])
                .filter_map(|part| part.trim().parse::<usize>().ok())
                .filter_map(|idx| blocked.get(idx.saturating_sub(1)).cloned())
                .collect()
        }
    };

    if selected.is_empty() {
        println!("{GRAY}No packages trusted.{RESET}");
        return Ok(());
    }

    write_trusted_dependencies(&pkg_json_path, &selected)?;
    println!(
        "{GREEN}✔{RESET} Added {} package(s) to {BOLD}trustedDependencies{RESET}.",
        selected.len()
    );

    let mut trusted_after: HashSet<String> = trusted;
    trusted_after.extend(selected.iter().cloned());
    let remaining = collect_blocked_scripts(&graph, &cwd, &trusted_after);
    write_blocked_list(&cwd, &remaining);

    let selected_set: HashSet<String> = selected.iter().cloned().collect();
    let executed = run_trusted_subset(&graph, &cwd, &selected_set, |stage, id| {
        println!("  {CYAN}▶{RESET} {stage} {id}");
    })
    .await?;

    println!(
        "{GREEN}✔{RESET} Trusted {} package(s) and executed {executed} script(s).",
        selected.len()
    );
    if !remaining.is_empty() {
        println!(
            "{YELLOW}⚠{RESET} {} package(s) are still blocked. Run {BOLD}zz trust{RESET} again to review them.",
            remaining.len()
        );
    }

    Ok(())
}
