use compact_str::CompactString;
use dashmap::DashMap;
use flate2::read::GzDecoder;
use futures::stream::{self, StreamExt};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use tar::Archive;
use thiserror::Error;
use tokio::sync::OnceCell;
use zz_core::{PackageId, ResolvedPackage};
use zz_registry::RegistryClient;
use zz_resolver::ResolutionGraph;

#[derive(Error, Debug)]
pub enum StoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP download failed for {pkg}: {source}")]
    Download {
        pkg: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("registry returned status {status} downloading {pkg}")]
    DownloadStatus { pkg: String, status: u16 },
    #[error("tarball extraction failed for {pkg}: {msg}")]
    Extract { pkg: String, msg: String },
    #[error("manifest parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("background task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("package {pkg} is not in the local store and --offline was requested")]
    OfflineMissing { pkg: String },
}

/// Progress event emitted while materializing a resolution graph.
pub struct MaterializeProgress<'a> {
    /// "Fetching" or "Linking".
    pub stage: &'static str,
    pub id: &'a PackageId,
    /// 1-based counter for this stage (events may complete out of order).
    pub done: usize,
    /// Total number of packages this stage will process.
    pub total: usize,
}

struct InflightGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> InflightGuard<'a> {
    fn new(counter: &'a AtomicUsize, max: &'a AtomicUsize) -> Self {
        let current = counter.fetch_add(1, Ordering::Relaxed) + 1;
        max.fetch_max(current, Ordering::Relaxed);
        Self { counter }
    }
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub rel_path: CompactString,
    pub hash: CompactString,
    pub mode: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageManifest {
    pub name: CompactString,
    pub version: CompactString,
    pub files: Vec<FileEntry>,
}

pub struct ContentStore {
    root_dir: PathBuf,
    files_dir: PathBuf,
    index_dir: PathBuf,
    in_flight: DashMap<PackageId, Arc<OnceCell<Arc<PackageManifest>>>>,
    debug_download_ns: AtomicU64,
    debug_unpack_ns: AtomicU64,
    debug_bytes: AtomicU64,
    debug_inflight: AtomicUsize,
    debug_max_inflight: AtomicUsize,
    debug_downloads: AtomicUsize,
    debug_file_link_ns: AtomicU64,
}

impl ContentStore {
    pub fn open_default() -> Result<Self, StoreError> {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self::open(home.join(".zz").join("store").join("v1"))
    }

    pub fn open(root_dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root_dir = root_dir.into();
        let files_dir = root_dir.join("files");
        let index_dir = root_dir.join("index");
        fs::create_dir_all(&files_dir)?;
        fs::create_dir_all(&index_dir)?;

        Ok(Self {
            root_dir,
            files_dir,
            index_dir,
            in_flight: DashMap::new(),
            debug_download_ns: AtomicU64::new(0),
            debug_unpack_ns: AtomicU64::new(0),
            debug_bytes: AtomicU64::new(0),
            debug_inflight: AtomicUsize::new(0),
            debug_max_inflight: AtomicUsize::new(0),
            debug_downloads: AtomicUsize::new(0),
            debug_file_link_ns: AtomicU64::new(0),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root_dir
    }

    pub fn clear(&self) -> Result<(), StoreError> {
        if self.root_dir.exists() {
            fs::remove_dir_all(&self.root_dir)?;
        }
        fs::create_dir_all(&self.files_dir)?;
        fs::create_dir_all(&self.index_dir)?;
        Ok(())
    }

    fn manifest_path(&self, id: &PackageId) -> PathBuf {
        let safe_name = id.name.replace('/', "+");
        self.index_dir
            .join(safe_name)
            .join(format!("{}.json", id.version))
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        let (prefix, rest) = hash.split_at(2.min(hash.len()));
        self.files_dir.join(prefix).join(rest)
    }

    pub async fn ensure_package(
        self: &Arc<Self>,
        registry: &RegistryClient,
        pkg: &ResolvedPackage,
    ) -> Result<Arc<PackageManifest>, StoreError> {
        let cell = self
            .in_flight
            .entry(pkg.id.clone())
            .or_insert_with(|| Arc::new(OnceCell::new()))
            .clone();

        cell.get_or_try_init(|| async {
            let manifest_file = self.manifest_path(&pkg.id);

            if manifest_file.exists() {
                if let Ok(bytes) = tokio::fs::read(&manifest_file).await {
                    if let Ok(manifest) = serde_json::from_slice::<PackageManifest>(&bytes) {
                        return Ok(Arc::new(manifest));
                    }
                }
            }

            let _inflight = InflightGuard::new(&self.debug_inflight, &self.debug_max_inflight);
            self.debug_downloads.fetch_add(1, Ordering::Relaxed);
            let download_start = Instant::now();
            let res = registry
                .http_client()
                .get(pkg.tarball_url.as_str())
                .send()
                .await
                .map_err(|source| StoreError::Download {
                    pkg: pkg.id.to_string(),
                    source,
                })?;

            let status = res.status().as_u16();
            if !res.status().is_success() {
                return Err(StoreError::DownloadStatus {
                    pkg: pkg.id.to_string(),
                    status,
                });
            }

            let tgz_bytes = res.bytes().await.map_err(|source| StoreError::Download {
                pkg: pkg.id.to_string(),
                source,
            })?;
            self.debug_download_ns.fetch_add(
                download_start.elapsed().as_nanos() as u64,
                Ordering::Relaxed,
            );
            self.debug_bytes
                .fetch_add(tgz_bytes.len() as u64, Ordering::Relaxed);
            drop(_inflight);

            let store = Arc::clone(self);
            let pkg_id = pkg.id.clone();

            let unpack_start = Instant::now();
            let manifest =
                tokio::task::spawn_blocking(move || store.unpack_to_cas(&pkg_id, &tgz_bytes))
                    .await??;
            self.debug_unpack_ns
                .fetch_add(unpack_start.elapsed().as_nanos() as u64, Ordering::Relaxed);

            Ok(Arc::new(manifest))
        })
        .await
        .cloned()
    }

    fn unpack_to_cas(
        &self,
        id: &PackageId,
        tgz_bytes: &[u8],
    ) -> Result<PackageManifest, StoreError> {
        let decoder = GzDecoder::new(tgz_bytes);
        let mut archive = Archive::new(decoder);
        let entries = archive.entries().map_err(|e| StoreError::Extract {
            pkg: id.to_string(),
            msg: e.to_string(),
        })?;

        let mut files = Vec::new();
        let mut buf = Vec::with_capacity(64 * 1024);
        let mut created_shards: rustc_hash::FxHashSet<PathBuf> = rustc_hash::FxHashSet::default();

        for entry_res in entries {
            let mut entry = entry_res.map_err(|e| StoreError::Extract {
                pkg: id.to_string(),
                msg: e.to_string(),
            })?;

            if !entry.header().entry_type().is_file() {
                continue;
            }

            let rel_path = {
                let raw_path = entry.path().map_err(|e| StoreError::Extract {
                    pkg: id.to_string(),
                    msg: e.to_string(),
                })?;

                let rel_str = match raw_path.to_str() {
                    Some(s) => match s.find('/') {
                        Some(idx) => &s[idx + 1..],
                        None => s,
                    },
                    None => continue,
                };

                if rel_str.is_empty() {
                    continue;
                }

                CompactString::new(rel_str)
            };

            let mode = entry.header().mode().unwrap_or(0o644);

            buf.clear();
            entry.read_to_end(&mut buf)?;

            let digest = Sha256::digest(&buf);
            let hash_hex = hex::encode(digest);
            let blob_dest = self.blob_path(&hash_hex);

            if !blob_dest.exists() {
                if let Some(parent) = blob_dest.parent() {
                    if !created_shards.contains(parent) {
                        fs::create_dir_all(parent)?;
                        created_shards.insert(parent.to_path_buf());
                    }
                }
                let tmp_path = blob_dest.with_extension(format!("tmp.{}", std::process::id()));
                fs::write(&tmp_path, &buf)?;
                let _ = fs::rename(&tmp_path, &blob_dest);
            }

            files.push(FileEntry {
                rel_path,
                hash: CompactString::new(&hash_hex),
                mode,
            });
        }

        let manifest = PackageManifest {
            name: id.name.clone(),
            version: id.version.clone(),
            files,
        };

        let manifest_path = self.manifest_path(id);
        if let Some(parent) = manifest_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = serde_json::to_vec(&manifest)?;
        let tmp_manifest = manifest_path.with_extension("tmp");
        fs::write(&tmp_manifest, serialized)?;
        fs::rename(&tmp_manifest, &manifest_path)?;

        Ok(manifest)
    }

    /// Clone a package's files from the content-addressable store into its
    /// virtual-store directory. Safe to call more than once; existing package
    /// directories are left untouched.
    fn link_package_files(
        &self,
        id: &PackageId,
        manifest: &PackageManifest,
        virtual_store: &Path,
    ) -> Result<(), StoreError> {
        let link_start = Instant::now();
        let pkg_store_nm = virtual_store
            .join(virtual_dir_name(id))
            .join("node_modules");
        let pkg_target = pkg_path(&pkg_store_nm, &id.name);

        if pkg_target.exists() {
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            let pkg_cache = self.root().join("pkg-cache").join(virtual_dir_name(id));
            if !pkg_cache.exists() {
                let tmp_cache = self.root().join("pkg-cache").join(format!(
                    ".tmp-{}-{}-{:?}",
                    virtual_dir_name(id),
                    std::process::id(),
                    std::thread::current().id()
                ));
                let _ = fs::remove_dir_all(&tmp_cache);
                self.materialize_files_to_dir(manifest, &tmp_cache)?;
                if fs::rename(&tmp_cache, &pkg_cache).is_err() {
                    let _ = fs::remove_dir_all(&tmp_cache);
                }
            }
            if pkg_cache.exists() {
                if let Some(parent) = pkg_target.parent() {
                    fs::create_dir_all(parent)?;
                }
                if clonefile_dir(&pkg_cache, &pkg_target) {
                    self.debug_file_link_ns
                        .fetch_add(link_start.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    return Ok(());
                }
            }
        }

        self.materialize_files_to_dir(manifest, &pkg_target)?;

        self.debug_file_link_ns
            .fetch_add(link_start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn materialize_files_to_dir(
        &self,
        manifest: &PackageManifest,
        target_dir: &Path,
    ) -> Result<(), StoreError> {
        fs::create_dir_all(target_dir)?;

        let mut created_dirs: rustc_hash::FxHashSet<&Path> = rustc_hash::FxHashSet::default();
        created_dirs.insert(Path::new(""));
        for file in &manifest.files {
            if let Some(rel_parent) = Path::new(file.rel_path.as_str()).parent() {
                if !rel_parent.as_os_str().is_empty() && created_dirs.insert(rel_parent) {
                    fs::create_dir_all(target_dir.join(rel_parent))?;
                }
            }
        }

        if manifest.files.len() > 16 {
            manifest.files.par_iter().try_for_each(|file| {
                let src_blob = self.blob_path(&file.hash);
                let dest_file = target_dir.join(file.rel_path.as_str());
                clone_or_link(&src_blob, &dest_file, file.mode)
            })?;
        } else {
            for file in &manifest.files {
                let src_blob = self.blob_path(&file.hash);
                let dest_file = target_dir.join(file.rel_path.as_str());
                clone_or_link(&src_blob, &dest_file, file.mode)?;
            }
        }

        Ok(())
    }

    pub async fn materialize_graph(
        self: &Arc<Self>,
        registry: Option<&RegistryClient>,
        registry_url: &str,
        graph: &ResolutionGraph,
        project_root: &Path,
        concurrency: usize,
        offline: bool,
    ) -> Result<bool, StoreError> {
        self.materialize_graph_with_progress(
            registry,
            registry_url,
            graph,
            project_root,
            concurrency,
            offline,
            |_| {},
        )
        .await
    }

    /// Link a graph into `node_modules`, downloading only the packages that are
    /// missing from the content store.
    ///
    /// Returns `true` when every package was available in the store already
    /// (i.e. no network access was needed).
    pub async fn materialize_graph_with_progress<F>(
        self: &Arc<Self>,
        registry: Option<&RegistryClient>,
        registry_url: &str,
        graph: &ResolutionGraph,
        project_root: &Path,
        concurrency: usize,
        offline: bool,
        on_progress: F,
    ) -> Result<bool, StoreError>
    where
        F: Fn(&MaterializeProgress<'_>) + Send + Sync,
    {
        let node_modules = project_root.join("node_modules");
        let virtual_store = node_modules.join(".zz");
        let bin_dir = node_modules.join(".bin");
        fs::create_dir_all(&virtual_store)?;
        fs::create_dir_all(&bin_dir)?;

        let manifest_map = self
            .ensure_manifests(
                registry,
                registry_url,
                graph,
                concurrency,
                offline,
                &virtual_store,
                &on_progress,
            )
            .await?;
        let all_cached = manifest_map.len() == graph.packages.len();
        self.link_graph(graph, project_root, &manifest_map, &on_progress)?;
        Ok(all_cached)
    }

    /// Make sure every package in the graph has a manifest in the content
    /// store, downloading and unpacking only what is missing.
    ///
    /// On a cold cache each package's files are linked into the virtual store
    /// as soon as its tarball has been unpacked, overlapping disk writes with
    /// downloads.
    pub async fn ensure_manifests<F>(
        self: &Arc<Self>,
        registry: Option<&RegistryClient>,
        registry_url: &str,
        graph: &ResolutionGraph,
        concurrency: usize,
        offline: bool,
        virtual_store: &Path,
        on_progress: &F,
    ) -> Result<FxHashMap<PackageId, Arc<PackageManifest>>, StoreError>
    where
        F: Fn(&MaterializeProgress<'_>) + Send + Sync,
    {
        let packages: Vec<&ResolvedPackage> = graph.packages.values().collect();

        let manifest_results: Vec<(&ResolvedPackage, Option<Arc<PackageManifest>>)> = packages
            .par_iter()
            .map(|pkg| {
                let manifest_file = self.manifest_path(&pkg.id);
                let cached = fs::read(&manifest_file)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<PackageManifest>(&bytes).ok())
                    .map(Arc::new);
                (*pkg, cached)
            })
            .collect();

        let mut manifest_map: FxHashMap<PackageId, Arc<PackageManifest>> =
            FxHashMap::with_capacity_and_hasher(packages.len(), Default::default());
        let mut missing_packages: Vec<&ResolvedPackage> = Vec::new();

        for (pkg, cached) in manifest_results {
            if let Some(m) = cached {
                manifest_map.insert(pkg.id.clone(), m);
            } else {
                missing_packages.push(pkg);
            }
        }

        let all_cached = missing_packages.is_empty();
        let _ = all_cached;
        if !missing_packages.is_empty() {
            if offline {
                return Err(StoreError::OfflineMissing {
                    pkg: missing_packages[0].id.to_string(),
                });
            }

            let owned_registry;
            let client = match registry {
                Some(r) => r,
                None => {
                    owned_registry = RegistryClient::new(registry_url).map_err(|e| {
                        StoreError::Io(std::io::Error::new(std::io::ErrorKind::Other, e))
                    })?;
                    &owned_registry
                }
            };
            let fetch_total = missing_packages.len();
            let fetch_done = AtomicUsize::new(0);
            let fetch_start = Instant::now();
            let downloaded: Vec<(PackageId, Arc<PackageManifest>)> = stream::iter(missing_packages)
                .map(|pkg| {
                    let store = Arc::clone(self);
                    let virtual_store = virtual_store.to_path_buf();
                    let cb = &on_progress;
                    let done = fetch_done.fetch_add(1, Ordering::Relaxed) + 1;
                    async move {
                        cb(&MaterializeProgress {
                            stage: "Fetching",
                            id: &pkg.id,
                            done,
                            total: fetch_total,
                        });
                        let manifest = store.ensure_package(client, pkg).await?;

                        // Cold-install optimization: hardlink this
                        // package's files while other tarballs are still
                        // downloading, instead of waiting for every
                        // download to finish before the linking pass.
                        let link_store = Arc::clone(&store);
                        let link_id = pkg.id.clone();
                        let link_manifest = Arc::clone(&manifest);
                        tokio::task::spawn_blocking(move || {
                            link_store.link_package_files(&link_id, &link_manifest, &virtual_store)
                        })
                        .await??;

                        Ok::<_, StoreError>((pkg.id.clone(), manifest))
                    }
                })
                .buffer_unordered(concurrency)
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;

            for (id, m) in downloaded {
                manifest_map.insert(id, m);
            }

            if std::env::var_os("ZZ_DEBUG_TIMING").is_some() {
                eprintln!(
                    "fetch phase wall: {:.3}s",
                    fetch_start.elapsed().as_secs_f64()
                );
            }
        }

        if std::env::var_os("ZZ_DEBUG_TIMING").is_some() {
            let dl = self.debug_download_ns.load(Ordering::Relaxed) as f64 / 1e9;
            let up = self.debug_unpack_ns.load(Ordering::Relaxed) as f64 / 1e9;
            let bytes = self.debug_bytes.load(Ordering::Relaxed);
            let downloads = self.debug_downloads.load(Ordering::Relaxed);
            let max = self.debug_max_inflight.load(Ordering::Relaxed);
            eprintln!(
                "store timing: download={dl:.3}s unpack={up:.3}s bytes={bytes} downloads={downloads} max_inflight={max} (seconds summed across tasks)"
            );
        }

        Ok(manifest_map)
    }

    /// Create every package directory, all dependency symlinks, the top-level
    /// links and the `.bin` shims. Files for freshly downloaded packages have
    /// usually already been placed by `ensure_manifests`; this pass links any
    /// remaining packages and builds the symlink structure.
    fn link_graph<F>(
        &self,
        graph: &ResolutionGraph,
        project_root: &Path,
        manifest_map: &FxHashMap<PackageId, Arc<PackageManifest>>,
        on_progress: &F,
    ) -> Result<(), StoreError>
    where
        F: Fn(&MaterializeProgress<'_>) + Send + Sync,
    {
        let node_modules = project_root.join("node_modules");
        let virtual_store = node_modules.join(".zz");
        let bin_dir = node_modules.join(".bin");

        let mut deps_by_name: FxHashMap<&str, Vec<&PackageId>> =
            FxHashMap::with_capacity_and_hasher(graph.packages.len(), Default::default());
        for id in graph.packages.keys() {
            deps_by_name.entry(id.name.as_str()).or_default().push(id);
        }

        let pkg_list: Vec<(&PackageId, &ResolvedPackage)> = graph.packages.iter().collect();
        let link_total = pkg_list.len();
        let link_done = AtomicUsize::new(0);
        let debug_file_link_ns = self.debug_file_link_ns.load(Ordering::Relaxed);

        pkg_list
            .par_iter()
            .try_for_each(|(id, pkg)| -> Result<(), StoreError> {
                let done = link_done.fetch_add(1, Ordering::Relaxed) + 1;
                on_progress(&MaterializeProgress {
                    stage: "Linking",
                    id,
                    done,
                    total: link_total,
                });
                // Files are normally already in place from the fetch phase;
                // link_package_files is a cheap no-op then and still covers
                // packages that came from the warm store.
                self.link_package_files(id, &manifest_map[id], &virtual_store)?;

                let pkg_store_nm = virtual_store
                    .join(virtual_dir_name(id))
                    .join("node_modules");

                for (dep_name, dep_range) in &pkg.dependencies {
                    let Some(dep_id) = select_dep(deps_by_name.get(dep_name.as_str()), dep_range)
                    else {
                        continue;
                    };
                    let dep_actual = pkg_path(
                        &virtual_store
                            .join(virtual_dir_name(dep_id))
                            .join("node_modules"),
                        &dep_id.name,
                    );
                    let link_loc = pkg_path(&pkg_store_nm, &dep_id.name);
                    if link_loc != dep_actual && !link_loc.exists() {
                        if let Some(parent) = link_loc.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        create_dir_symlink(&dep_actual, &link_loc)?;
                    }
                }

                Ok(())
            })?;

        for (root_name, root_id) in &graph.root_packages {
            let actual_pkg_dir = pkg_path(
                &virtual_store
                    .join(virtual_dir_name(root_id))
                    .join("node_modules"),
                root_name,
            );
            let top_link = pkg_path(&node_modules, root_name);

            if top_link.exists() || top_link.symlink_metadata().is_ok() {
                let _ = fs::remove_dir(&top_link)
                    .or_else(|_| fs::remove_dir_all(&top_link))
                    .or_else(|_| fs::remove_file(&top_link));
            }
            if let Some(parent) = top_link.parent() {
                fs::create_dir_all(parent)?;
            }
            create_dir_symlink(&actual_pkg_dir, &top_link)?;

            if let Some(pkg) = graph.packages.get(root_id) {
                for (bin_name, rel_bin) in &pkg.bin {
                    let bin_target = actual_pkg_dir.join(rel_bin.trim_start_matches("./"));
                    let bin_link = bin_dir.join(bin_name.as_str());
                    let _ = fs::remove_file(&bin_link);
                    if bin_target.exists() {
                        set_executable(&bin_target);
                        create_file_symlink(&bin_target, &bin_link)?;
                    }
                }
            }
        }

        Ok(())
    }
}

pub fn virtual_dir_name(id: &PackageId) -> String {
    format!("{}@{}", id.name.replace('/', "+"), id.version)
}

/// Pick the dependency link target for a dependency spec.
///
/// Multiple majors of one package can coexist in a graph (for example
/// `eslint@8` and `eslint@10`). Choosing the highest version blindly wires
/// packages to a major they do not support; prefer the version that actually
/// satisfies the spec and fall back to the highest one for odd ranges.
fn select_dep<'a>(candidates: Option<&Vec<&'a PackageId>>, range: &str) -> Option<&'a PackageId> {
    let candidates = candidates?;
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }
    let parsed = node_semver::Range::parse(range).ok();
    candidates
        .iter()
        .copied()
        .filter(|id| match &parsed {
            Some(parsed) => node_semver::Version::parse(id.version.as_str())
                .map(|version| parsed.satisfies(&version))
                .unwrap_or(false),
            None => false,
        })
        .max_by(|a, b| {
            let va = node_semver::Version::parse(a.version.as_str());
            let vb = node_semver::Version::parse(b.version.as_str());
            match (va, vb) {
                (Ok(va), Ok(vb)) => va.cmp(&vb),
                (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
                (Err(_), Ok(_)) => std::cmp::Ordering::Less,
                (Err(_), Err(_)) => a.version.cmp(&b.version),
            }
        })
        .or_else(|| candidates.first().copied())
}

fn pkg_path(base_nm: &Path, name: &str) -> PathBuf {
    name.split('/')
        .fold(base_nm.to_path_buf(), |acc, part| acc.join(part))
}

#[cfg(target_os = "macos")]
fn clonefile_dir(src: &Path, dest: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_src) = CString::new(src.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_dest) = CString::new(dest.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_src and c_dest are valid NUL-terminated C strings.
    unsafe { libc::clonefile(c_src.as_ptr(), c_dest.as_ptr(), 0) == 0 }
}

fn clone_or_link(src: &Path, dest: &Path, mode: u32) -> Result<(), StoreError> {
    if fs::hard_link(src, dest).is_err() {
        reflink_copy::reflink_or_copy(src, dest)?;
    }
    #[cfg(unix)]
    if mode & 0o111 != 0 {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(mode));
    }
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode() | 0o755;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) {}

#[cfg(unix)]
fn create_dir_symlink(src: &Path, dest: &Path) -> Result<(), StoreError> {
    std::os::unix::fs::symlink(src, dest)?;
    Ok(())
}

#[cfg(windows)]
fn create_dir_symlink(src: &Path, dest: &Path) -> Result<(), StoreError> {
    if std::os::windows::fs::symlink_dir(src, dest).is_ok() {
        return Ok(());
    }
    // Fall back to an NTFS directory junction, which does not require
    // Administrator privileges or Developer Mode on Windows.
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(dest)
        .arg(src)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "failed to create directory junction {} -> {}",
                dest.display(),
                src.display()
            ),
        )))
    }
}

#[cfg(unix)]
fn create_file_symlink(src: &Path, dest: &Path) -> Result<(), StoreError> {
    std::os::unix::fs::symlink(src, dest)?;
    Ok(())
}

#[cfg(windows)]
fn create_file_symlink(src: &Path, dest: &Path) -> Result<(), StoreError> {
    if std::os::windows::fs::symlink_file(src, dest).is_ok() {
        return Ok(());
    }
    // Fall back to hard link or copy when symlink_file fails due to
    // missing SeCreateSymbolicLinkPrivilege (OS error 1314).
    if fs::hard_link(src, dest).is_err() {
        fs::copy(src, dest)?;
    }
    Ok(())
}
