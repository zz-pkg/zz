use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use thiserror::Error;
use tokio::process::Command;
use zz_core::PackageId;
use zz_resolver::ResolutionGraph;
use zz_store::virtual_dir_name;

pub const LIFECYCLE_STAGES: [&str; 3] = ["preinstall", "install", "postinstall"];

#[derive(Error, Debug)]
pub enum ScriptError {
    #[error("I/O error reading package.json: {0}")]
    Io(#[from] std::io::Error),
    #[error("lifecycle script '{stage}' failed for {pkg} with exit code {code:?}:\n{stderr}")]
    ExecutionFailed {
        pkg: String,
        stage: String,
        code: Option<i32>,
        stderr: String,
    },
}

#[derive(Debug, Deserialize, Default)]
struct PackageScriptsManifest {
    #[serde(default)]
    scripts: FxHashMap<String, String>,
}

#[derive(Debug, Default, Clone)]
pub struct ScriptRunResult {
    pub executed: usize,
    pub blocked: Vec<String>,
}

fn package_dir(project_root: &Path, id: &PackageId) -> PathBuf {
    let store_nm = project_root
        .join("node_modules")
        .join(".zz")
        .join(virtual_dir_name(id))
        .join("node_modules");
    id.name
        .split('/')
        .fold(store_nm, |acc, part| acc.join(part))
}

fn read_manifest(project_root: &Path, id: &PackageId) -> Option<PackageScriptsManifest> {
    let bytes = fs::read(package_dir(project_root, id).join("package.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn manifest_has_lifecycle(manifest: &PackageScriptsManifest) -> bool {
    LIFECYCLE_STAGES
        .iter()
        .any(|stage| manifest.scripts.contains_key(*stage))
}

/// All packages in the graph that actually declare a lifecycle script, based on
/// the extracted `package.json` (more reliable than registry metadata).
fn collect_script_packages(graph: &ResolutionGraph, project_root: &Path) -> Vec<PackageId> {
    let mut found: Vec<PackageId> = graph
        .packages
        .values()
        .filter(|pkg| {
            read_manifest(project_root, &pkg.id)
                .is_some_and(|manifest| manifest_has_lifecycle(&manifest))
        })
        .map(|pkg| pkg.id.clone())
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.version.cmp(&b.version)));
    found
}

/// Names of packages whose lifecycle scripts are currently blocked.
pub fn collect_blocked_scripts(
    graph: &ResolutionGraph,
    project_root: &Path,
    trusted: &HashSet<String>,
) -> Vec<String> {
    let mut blocked: Vec<String> = collect_script_packages(graph, project_root)
        .into_iter()
        .filter(|id| !trusted.contains(id.name.as_str()))
        .map(|id| id.name.to_string())
        .collect();
    blocked.sort();
    blocked.dedup();
    blocked
}

/// Persist the blocked list for `zz trust` to display. Removes the file when
/// nothing is blocked.
pub fn write_blocked_list(project_root: &Path, blocked: &[String]) {
    let blocked_path = project_root
        .join("node_modules")
        .join(".zz")
        .join("blocked.json");
    if blocked.is_empty() {
        let _ = fs::remove_file(&blocked_path);
        return;
    }
    if let Some(parent) = blocked_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec(blocked) {
        let _ = fs::write(&blocked_path, json);
    }
}

pub async fn run_lifecycle_scripts<F>(
    graph: &ResolutionGraph,
    project_root: &Path,
    trusted: &HashSet<String>,
    mut on_progress: F,
) -> Result<ScriptRunResult, ScriptError>
where
    F: FnMut(&str, &PackageId),
{
    let all_with_scripts = collect_script_packages(graph, project_root);

    let mut blocked: Vec<String> = all_with_scripts
        .iter()
        .filter(|id| !trusted.contains(id.name.as_str()))
        .map(|id| id.name.to_string())
        .collect();
    blocked.sort();
    blocked.dedup();
    write_blocked_list(project_root, &blocked);

    let candidates: Vec<PackageId> = all_with_scripts
        .into_iter()
        .filter(|id| trusted.contains(id.name.as_str()))
        .collect();

    let executed = execute_scripts(graph, project_root, &candidates, &mut on_progress).await?;

    Ok(ScriptRunResult { executed, blocked })
}

/// Run lifecycle scripts only for packages the user just trusted. Used by
/// `zz trust` so previously trusted packages are not executed again.
pub async fn run_trusted_subset<F>(
    graph: &ResolutionGraph,
    project_root: &Path,
    selected: &HashSet<String>,
    mut on_progress: F,
) -> Result<usize, ScriptError>
where
    F: FnMut(&str, &PackageId),
{
    let candidates: Vec<PackageId> = collect_script_packages(graph, project_root)
        .into_iter()
        .filter(|id| selected.contains(id.name.as_str()))
        .collect();

    execute_scripts(graph, project_root, &candidates, &mut on_progress).await
}

async fn execute_scripts<F>(
    graph: &ResolutionGraph,
    project_root: &Path,
    candidates: &[PackageId],
    on_progress: &mut F,
) -> Result<usize, ScriptError>
where
    F: FnMut(&str, &PackageId),
{
    if candidates.is_empty() {
        return Ok(0);
    }

    let ordered_ids = order_by_dependencies(graph, candidates);

    let top_bin_dir = project_root.join("node_modules").join(".bin");
    let base_path = env::var_os("PATH").unwrap_or_default();
    let mut executed_count = 0;

    for id in ordered_ids {
        let pkg_dir = package_dir(project_root, &id);
        let Ok(raw_json) = fs::read(pkg_dir.join("package.json")) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<PackageScriptsManifest>(&raw_json) else {
            continue;
        };

        let local_bin = project_root
            .join("node_modules")
            .join(".zz")
            .join(virtual_dir_name(&id))
            .join("node_modules")
            .join(".bin");
        let mut path_entries: Vec<PathBuf> = vec![local_bin, top_bin_dir.clone()];
        path_entries.extend(env::split_paths(&base_path));
        let joined_path = env::join_paths(path_entries).unwrap_or_else(|_| base_path.clone());

        for stage in LIFECYCLE_STAGES {
            let Some(cmd_str) = manifest.scripts.get(stage) else {
                continue;
            };
            on_progress(stage, &id);

            let output =
                run_shell_command(cmd_str, &pkg_dir, &joined_path, stage, project_root, &id)
                    .await?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if stage == "postinstall" {
                    eprintln!(
                        "warning: postinstall script failed for {} (exit {:?}): {}",
                        id,
                        output.status.code(),
                        stderr
                    );
                    continue;
                }
                return Err(ScriptError::ExecutionFailed {
                    pkg: id.to_string(),
                    stage: stage.to_string(),
                    code: output.status.code(),
                    stderr,
                });
            }
            executed_count += 1;
        }
    }

    Ok(executed_count)
}

fn order_by_dependencies(graph: &ResolutionGraph, candidates: &[PackageId]) -> Vec<PackageId> {
    let mut dag = DiGraph::<PackageId, ()>::new();
    let mut node_indices = FxHashMap::default();

    for id in candidates {
        let idx = dag.add_node(id.clone());
        node_indices.insert(id.clone(), idx);
    }

    for id in candidates {
        if let Some(pkg) = graph.packages.get(id) {
            let pkg_idx = node_indices[id];
            for dep_name in pkg.dependencies.keys() {
                for (other_id, &other_idx) in &node_indices {
                    if other_id.name == *dep_name && other_id != id {
                        // Dependency runs before dependent.
                        dag.add_edge(other_idx, pkg_idx, ());
                    }
                }
            }
        }
    }

    match toposort(&dag, None) {
        Ok(indices) => indices.into_iter().map(|i| dag[i].clone()).collect(),
        Err(_) => candidates.to_vec(),
    }
}

async fn run_shell_command(
    cmd_str: &str,
    cwd: &Path,
    path_env: &std::ffi::OsStr,
    stage: &str,
    project_root: &Path,
    id: &PackageId,
) -> Result<std::process::Output, std::io::Error> {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd_str);
        c
    };

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd_str]);
        c
    };

    cmd.current_dir(cwd)
        .env("PATH", path_env)
        .env("npm_lifecycle_event", stage)
        .env("npm_package_name", id.name.as_str())
        .env("npm_package_version", id.version.as_str())
        .env("INIT_CWD", project_root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
}
