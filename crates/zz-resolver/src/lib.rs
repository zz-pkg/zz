use compact_str::CompactString;
use dashmap::{DashMap, DashSet};
use futures::future::try_join_all;
use node_semver::{Range, Version};
use rustc_hash::FxHashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use zz_core::{CachedResolution, PackageId, PackageSpec, ResolutionCache, ResolvedPackage};
use zz_registry::{AbbreviatedPackument, AbbreviatedVersion, RegistryClient, RegistryError};

#[derive(Error, Debug)]
pub enum ResolveError {
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error("no version of '{name}' matches range '{range}'")]
    NoMatchingVersion { name: String, range: String },
    #[error("invalid semver range '{range}' for '{name}': {msg}")]
    InvalidRange {
        name: String,
        range: String,
        msg: String,
    },
    #[error(
        "'{name}@{range}' is not available in the local store (--offline); run an online install first"
    )]
    OfflineMiss { name: String, range: String },
}

pub struct ResolutionGraph {
    pub root_packages: FxHashMap<CompactString, PackageId>,
    pub packages: FxHashMap<PackageId, ResolvedPackage>,
}

pub struct Resolver {
    registry: Arc<RegistryClient>,
    visited_specs: DashSet<(CompactString, CompactString)>,
    resolved_nodes: DashMap<PackageId, ResolvedPackage>,
    root_map: DashMap<CompactString, PackageId>,
    /// Peer ranges discovered while walking the regular dependency graph. They
    /// are resolved in a second phase so an existing satisfying version can be
    /// reused instead of installing a second major version.
    peer_requirements: DashSet<(CompactString, CompactString)>,
    resolution_cache: Option<Arc<ResolutionCache>>,
    cache_max_age: Option<Duration>,
    offline: bool,
}

impl Resolver {
    pub fn new(registry: Arc<RegistryClient>) -> Self {
        Self {
            registry,
            visited_specs: DashSet::new(),
            resolved_nodes: DashMap::new(),
            root_map: DashMap::new(),
            peer_requirements: DashSet::new(),
            resolution_cache: None,
            cache_max_age: None,
            offline: false,
        }
    }

    /// Enable the on-disk resolution cache. `cache_max_age` controls how old a
    /// cached resolution may be before it is refreshed from the network.
    pub fn with_resolution_cache(
        mut self,
        cache: Arc<ResolutionCache>,
        cache_max_age: Option<Duration>,
        offline: bool,
    ) -> Self {
        self.resolution_cache = Some(cache);
        self.cache_max_age = cache_max_age;
        self.offline = offline;
        self
    }

    pub async fn resolve(
        self: &Arc<Self>,
        specs: &[PackageSpec],
    ) -> Result<ResolutionGraph, ResolveError> {
        self.clone().resolve_with_progress(specs, |_| {}).await
    }

    pub async fn resolve_with_progress<F>(
        self: Arc<Self>,
        specs: &[PackageSpec],
        on_progress: F,
    ) -> Result<ResolutionGraph, ResolveError>
    where
        F: Fn(&PackageId) + Send + Sync + 'static,
    {
        let cb: Arc<dyn Fn(&PackageId) + Send + Sync> = Arc::new(on_progress);
        let tasks = specs.iter().map(|spec| {
            self.clone().resolve_node_with_cb(
                spec.name.clone(),
                spec.range.clone(),
                true,
                Arc::clone(&cb),
            )
        });

        try_join_all(tasks).await?;
        self.resolve_peer_requirements(Arc::clone(&cb)).await?;

        let root_packages = self
            .root_map
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();

        let packages = self
            .resolved_nodes
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();

        Ok(ResolutionGraph {
            root_packages,
            packages,
        })
    }

    /// Resolve peer requirements found in the regular graph.
    ///
    /// npm (and Bun) satisfy a peer from an already-installed package when one
    /// matches. Resolving every peer range independently instead pulls in the
    /// newest major for open ranges like `>=16.8.0` (e.g. React 19 next to
    /// React 18, ESLint 10 next to ESLint 8) and makes cold installs download
    /// and link whole extra dependency trees.
    async fn resolve_peer_requirements(
        self: &Arc<Self>,
        on_progress: Arc<dyn Fn(&PackageId) + Send + Sync>,
    ) -> Result<(), ResolveError> {
        let mut checked: rustc_hash::FxHashSet<(CompactString, CompactString)> =
            rustc_hash::FxHashSet::default();
        loop {
            let pending: Vec<(CompactString, CompactString)> = self
                .peer_requirements
                .iter()
                .filter(|entry| !checked.contains(entry.key()))
                .map(|entry| entry.key().clone())
                .collect();
            if pending.is_empty() {
                break;
            }

            for (name, range) in pending {
                checked.insert((name.clone(), range.clone()));
                if let Some(existing) = self.best_satisfying(&name, &range) {
                    // Remember the concrete version for this range so a later
                    // install without a lockfile reuses it as well.
                    if let Some(cache) = &self.resolution_cache {
                        cache.put(&name, &range, &existing);
                    }
                    continue;
                }
                self.clone()
                    .resolve_node_with_cb(name, range, false, Arc::clone(&on_progress))
                    .await?;
            }
        }
        Ok(())
    }

    fn best_satisfying(&self, name: &str, range: &str) -> Option<ResolvedPackage> {
        let parsed = Range::parse(range).ok()?;
        self.resolved_nodes
            .iter()
            .filter(|entry| entry.key().name.as_str() == name)
            .filter_map(|entry| {
                Version::parse(entry.key().version.as_str())
                    .ok()
                    .map(|version| (version, entry.value().clone()))
            })
            .filter(|(version, _)| parsed.satisfies(version))
            .max_by(|(a, _), (b, _)| a.cmp(b))
            .map(|(_, package)| package)
    }

    fn resolve_node_with_cb(
        self: Arc<Self>,
        name: CompactString,
        range: CompactString,
        is_root: bool,
        on_progress: Arc<dyn Fn(&PackageId) + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ResolveError>> + Send>> {
        Box::pin(async move {
            let pair = (name.clone(), range.clone());
            if !self.visited_specs.insert(pair) {
                return Ok(());
            }

            // Fast path: rebuild this node straight from the local store when
            // we resolved this exact (name, range) recently. This works with
            // or without a lockfile and never touches the network when it
            // hits.
            let cached = self.resolution_cache.as_ref().and_then(|cache| {
                // A zero TTL explicitly disables cache reads (used by
                // --force) while still letting --offline use whatever is
                // cached.
                if !self.offline && self.cache_max_age.is_some_and(|ttl| ttl.is_zero()) {
                    return None;
                }
                let max_age = if self.offline {
                    None
                } else {
                    self.cache_max_age
                };
                cache.get(&name, &range, max_age)
            });

            let cached = match cached {
                Some(CachedResolution::Package(pkg)) if cached_satisfies_range(&pkg, &range) => {
                    Some(CachedResolution::Package(pkg))
                }
                Some(CachedResolution::Package(_)) => None,
                Some(CachedResolution::Filtered) => return Ok(()),
                None => None,
            };

            let (resolved, optional_deps) = match cached {
                Some(CachedResolution::Package(pkg)) => {
                    let optional = pkg.optional_dependencies.clone();
                    (*pkg, optional)
                }
                None => {
                    if self.offline {
                        return Err(ResolveError::OfflineMiss {
                            name: name.to_string(),
                            range: range.to_string(),
                        });
                    }
                    match self.resolve_from_registry(&name, &range).await? {
                        Some(found) => found,
                        // Filtered out because it does not support this
                        // platform (same behavior as npm's optional logic).
                        None => return Ok(()),
                    }
                }
                Some(CachedResolution::Filtered) => return Ok(()),
            };

            let pkg_id = resolved.id.clone();
            on_progress(&pkg_id);

            for (peer_name, peer_range) in &resolved.peer_dependencies {
                self.peer_requirements
                    .insert((peer_name.clone(), peer_range.clone()));
            }

            if is_root {
                self.root_map.insert(pkg_id.name.clone(), pkg_id.clone());
            }

            if self.resolved_nodes.contains_key(&pkg_id) {
                return Ok(());
            }

            let dependencies = resolved.dependencies.clone();
            self.resolved_nodes.insert(pkg_id.clone(), resolved);

            if dependencies.is_empty() {
                return Ok(());
            }

            let dep_futures = dependencies.iter().map(|(dep_name, dep_range)| {
                let is_optional = optional_deps.contains_key(dep_name);
                let resolver = self.clone();
                let dep_name = dep_name.clone();
                let dep_range = dep_range.clone();
                let cb = Arc::clone(&on_progress);
                async move {
                    let result = resolver
                        .resolve_node_with_cb(dep_name, dep_range, false, cb)
                        .await;
                    if is_optional { Ok(()) } else { result }
                }
            });

            try_join_all(dep_futures).await?;
            Ok(())
        })
    }

    async fn resolve_from_registry(
        &self,
        name: &CompactString,
        range: &CompactString,
    ) -> Result<Option<(ResolvedPackage, FxHashMap<CompactString, CompactString>)>, ResolveError>
    {
        let packument = self.registry.get_packument(name).await?;
        let matched = select_version(&packument, range)?;

        if !matched.matches_current_platform() {
            // Resolved to something that does not run here; treat the spec as
            // absent. This mirrors npm's platform filtering. Cache the
            // negative result so offline/fast-path installs do not keep
            // rediscovering it.
            if let Some(cache) = &self.resolution_cache {
                cache.put_filtered(name, range);
            }
            return Ok(None);
        }

        let mut bin_map = FxHashMap::default();
        for (bin_name, bin_path) in &matched.bin {
            let resolved_bin = if bin_name == "__default__" {
                matched
                    .name
                    .rsplit('/')
                    .next()
                    .unwrap_or(&matched.name)
                    .into()
            } else {
                bin_name.clone()
            };
            bin_map.insert(resolved_bin, bin_path.clone());
        }

        let mut all_deps = matched.dependencies.clone();

        // Optional dependencies are installed when they are available. Keep
        // them in the dependency map so the linker can find them, and remember
        // which ones are optional so resolution failures are not fatal.
        for (dep_name, dep_range) in &matched.optional_dependencies {
            all_deps
                .entry(dep_name.clone())
                .or_insert_with(|| dep_range.clone());
        }

        // Peers are handled in a separate phase after the regular graph has
        // been resolved. Only keep peers that are not already regular deps and
        // that are not marked optional.
        let mut peer_deps = FxHashMap::default();
        for (peer_name, peer_range) in &matched.peer_dependencies {
            let is_optional_peer = matched
                .peer_dependencies_meta
                .get(peer_name)
                .is_some_and(|m| m.optional);
            if !is_optional_peer && !all_deps.contains_key(peer_name) {
                peer_deps.insert(peer_name.clone(), peer_range.clone());
            }
        }

        let pkg_id = PackageId {
            name: matched.name.clone(),
            version: matched.version.clone(),
        };

        let resolved = ResolvedPackage {
            id: pkg_id,
            tarball_url: matched.dist.tarball.clone(),
            integrity: matched.dist.integrity.clone(),
            shasum: matched.dist.shasum.clone(),
            dependencies: all_deps,
            optional_dependencies: matched.optional_dependencies.clone(),
            peer_dependencies: peer_deps,
            bin: bin_map,
            has_install_script: matched.has_install_script,
        };

        if let Some(cache) = &self.resolution_cache {
            cache.put(name, range, &resolved);
        }

        Ok(Some((resolved, matched.optional_dependencies.clone())))
    }
}

fn cached_satisfies_range(pkg: &ResolvedPackage, range: &str) -> bool {
    if pkg.id.name.is_empty() {
        return false;
    }
    let Ok(parsed_range) = Range::parse(range) else {
        // Dist tags such as `latest` cannot be validated; freshness is
        // enforced by the cache TTL instead.
        return true;
    };
    Version::parse(pkg.id.version.as_str())
        .map(|v| parsed_range.satisfies(&v))
        .unwrap_or(false)
}

fn select_version<'a>(
    packument: &'a AbbreviatedPackument,
    range_str: &str,
) -> Result<&'a AbbreviatedVersion, ResolveError> {
    if let Some(tagged_ver) = packument.dist_tags.get(range_str) {
        if let Some(meta) = packument.versions.get(tagged_ver) {
            return Ok(meta);
        }
    }

    if let Some(meta) = packument.versions.get(range_str) {
        return Ok(meta);
    }

    let parsed_range = Range::parse(range_str).map_err(|e| ResolveError::InvalidRange {
        name: packument.name.to_string(),
        range: range_str.to_string(),
        msg: e.to_string(),
    })?;

    let mut best_ver: Option<(Version, &'a AbbreviatedVersion)> = None;

    for (ver_str, meta) in &packument.versions {
        if let Ok(v) = Version::parse(ver_str) {
            if parsed_range.satisfies(&v) {
                match &best_ver {
                    Some((current_best, _)) if &v <= current_best => {}
                    _ => best_ver = Some((v, meta)),
                }
            }
        }
    }

    best_ver
        .map(|(_, meta)| meta)
        .ok_or_else(|| ResolveError::NoMatchingVersion {
            name: packument.name.to_string(),
            range: range_str.to_string(),
        })
}
