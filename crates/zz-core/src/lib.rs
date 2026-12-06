pub mod config;
pub use config::ZZConfig;

use compact_str::CompactString;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum CoreError {
    #[error("invalid package specifier: {0}")]
    InvalidSpec(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackageSpec {
    pub name: CompactString,
    pub range: CompactString,
}

impl PackageSpec {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let input = raw.trim();
        if input.is_empty() {
            return Err(CoreError::InvalidSpec(raw.to_string()));
        }

        if let Some(rest) = input.strip_prefix('@') {
            let slash = rest
                .find('/')
                .ok_or_else(|| CoreError::InvalidSpec(raw.to_string()))?;
            let after_slash = &rest[slash + 1..];
            if after_slash.is_empty() {
                return Err(CoreError::InvalidSpec(raw.to_string()));
            }
            return match after_slash.find('@') {
                Some(at) => {
                    let name = &input[..1 + slash + 1 + at];
                    let range = &after_slash[at + 1..];
                    Ok(Self {
                        name: CompactString::new(name),
                        range: CompactString::new(if range.is_empty() { "latest" } else { range }),
                    })
                }
                None => Ok(Self {
                    name: CompactString::new(input),
                    range: CompactString::const_new("latest"),
                }),
            };
        }

        match input.find('@') {
            Some(at) => {
                let name = &input[..at];
                let range = &input[at + 1..];
                if name.is_empty() {
                    return Err(CoreError::InvalidSpec(raw.to_string()));
                }
                Ok(Self {
                    name: CompactString::new(name),
                    range: CompactString::new(if range.is_empty() { "latest" } else { range }),
                })
            }
            None => Ok(Self {
                name: CompactString::new(input),
                range: CompactString::const_new("latest"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackageId {
    pub name: CompactString,
    pub version: CompactString,
}

impl std::fmt::Display for PackageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedPackage {
    pub id: PackageId,
    pub tarball_url: CompactString,
    pub integrity: Option<CompactString>,
    pub shasum: Option<CompactString>,
    pub dependencies: FxHashMap<CompactString, CompactString>,
    /// Subset of `dependencies` that npm treats as optional. These are still
    /// linked when present, but failures to resolve them are not fatal.
    #[serde(default)]
    pub optional_dependencies: FxHashMap<CompactString, CompactString>,
    /// Non-optional peer requirements. These are resolved after the regular
    /// dependency graph so an already-installed satisfying version is reused
    /// instead of pulling in a second, newer major version.
    #[serde(default)]
    pub peer_dependencies: FxHashMap<CompactString, CompactString>,
    pub bin: FxHashMap<CompactString, CompactString>,
    pub has_install_script: bool,
}

/// On-disk cache of previously resolved `(name, range) -> package` pairs.
///
/// This powers the "fast path from the store" when no `zz.lockb` exists: a
/// repeated install can rebuild the whole resolution graph from the local
/// store without touching the network, as long as the cached entries are still
/// considered fresh (or the install is offline).
#[derive(Debug, Clone)]
pub struct ResolutionCache {
    dir: std::path::PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
struct CacheEntry {
    name: CompactString,
    range: CompactString,
    cached_at: u64,
    /// `None` records a negative result: the spec exists but does not support
    /// the current platform, so it is intentionally skipped.
    package: Option<ResolvedPackage>,
}

/// Result of a successful resolution-cache lookup.
pub enum CachedResolution {
    Package(Box<ResolvedPackage>),
    /// The package was resolved but filtered out for this platform.
    Filtered,
}

impl ResolutionCache {
    /// Open a cache rooted at `dir`.
    pub fn open(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Build a cache namespace for a registry so that different registries
    /// never share resolved entries.
    pub fn for_registry(store_root: &std::path::Path, registry_url: &str) -> Self {
        let namespace = fnv1a_hex(registry_url.trim_end_matches('/').as_bytes());
        Self::open(store_root.join("resolutions").join(namespace))
    }

    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    fn entry_path(&self, name: &str, range: &str) -> std::path::PathBuf {
        let safe_name = name.replace('/', "+");
        let key = format!("{name}\u{0}{range}");
        self.dir
            .join(safe_name)
            .join(format!("{}.json", fnv1a_hex(key.as_bytes())))
    }

    /// Look up a cached resolution.
    ///
    /// `max_age = None` accepts any age (used for `--offline`), while
    /// `Some(ttl)` ignores entries older than `ttl`.
    pub fn get(
        &self,
        name: &str,
        range: &str,
        max_age: Option<std::time::Duration>,
    ) -> Option<CachedResolution> {
        let bytes = std::fs::read(self.entry_path(name, range)).ok()?;
        let entry: CacheEntry = serde_json::from_slice(&bytes).ok()?;
        if entry.name != name || entry.range != range {
            return None;
        }
        if let Some(max_age) = max_age {
            if max_age.is_zero() {
                return None;
            }
            let now = unix_now();
            if now.saturating_sub(entry.cached_at) > max_age.as_secs() {
                return None;
            }
        }
        Some(match entry.package {
            Some(package) => CachedResolution::Package(Box::new(package)),
            None => CachedResolution::Filtered,
        })
    }

    /// Persist a resolved package. Errors are ignored: the cache is an
    /// optimization, never a correctness requirement.
    pub fn put(&self, name: &str, range: &str, package: &ResolvedPackage) {
        self.write_entry(name, range, Some(package));
    }

    /// Persist a negative (platform-filtered) resolution.
    pub fn put_filtered(&self, name: &str, range: &str) {
        self.write_entry(name, range, None);
    }

    fn write_entry(&self, name: &str, range: &str, package: Option<&ResolvedPackage>) {
        let entry = CacheEntry {
            name: CompactString::new(name),
            range: CompactString::new(range),
            cached_at: unix_now(),
            package: package.cloned(),
        };
        let Ok(bytes) = serde_json::to_vec(&entry) else {
            return;
        };
        let path = self.entry_path(name, range);
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_package(name: &str, version: &str) -> ResolvedPackage {
        ResolvedPackage {
            id: PackageId {
                name: CompactString::new(name),
                version: CompactString::new(version),
            },
            tarball_url: CompactString::new(format!("https://example.test/{name}/-/{version}.tgz")),
            integrity: None,
            shasum: None,
            dependencies: FxHashMap::default(),
            optional_dependencies: FxHashMap::default(),
            peer_dependencies: FxHashMap::default(),
            bin: FxHashMap::default(),
            has_install_script: false,
        }
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = format!(
                "zz-core-test-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            Self(std::env::temp_dir().join(unique))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolution_cache_roundtrip_and_ttl() {
        let dir = TempDir::new("roundtrip");
        let cache = ResolutionCache::open(&dir.0);
        let package = sample_package("lodash", "4.17.21");

        cache.put("lodash", "^4.17.0", &package);

        let hit = cache.get("lodash", "^4.17.0", None).expect("cache hit");
        match hit {
            CachedResolution::Package(cached) => {
                assert_eq!(cached.id, package.id);
                assert_eq!(cached.tarball_url, package.tarball_url);
            }
            CachedResolution::Filtered => panic!("expected a package entry"),
        }

        // Zero TTL treats the entry as immediately stale.
        assert!(
            cache
                .get("lodash", "^4.17.0", Some(Duration::ZERO))
                .is_none()
        );
        // But a missing range is always a miss.
        assert!(cache.get("lodash", "^5.0.0", None).is_none());
    }

    #[test]
    fn resolution_cache_negative_entries() {
        let dir = TempDir::new("filtered");
        let cache = ResolutionCache::open(&dir.0);

        cache.put_filtered("@esbuild/linux-s390x", "0.25.0");

        assert!(matches!(
            cache.get("@esbuild/linux-s390x", "0.25.0", None),
            Some(CachedResolution::Filtered)
        ));
    }

    #[test]
    fn parses_scoped_package_specs() {
        let spec = PackageSpec::parse("@scope/pkg@^1.2.3").unwrap();
        assert_eq!(spec.name.as_str(), "@scope/pkg");
        assert_eq!(spec.range.as_str(), "^1.2.3");

        let spec = PackageSpec::parse("@scope/pkg").unwrap();
        assert_eq!(spec.name.as_str(), "@scope/pkg");
        assert_eq!(spec.range.as_str(), "latest");
    }
}
