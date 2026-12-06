use compact_str::CompactString;
use memmap2::Mmap;
use rkyv::{Archive, Deserialize, Serialize, rancor::Error as RkyvError};
use rustc_hash::FxHashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use thiserror::Error;
use zz_core::{PackageId, ResolvedPackage};
use zz_resolver::ResolutionGraph;

const MAGIC_HEADER: &[u8; 8] = b"ZZLOCK\x00\x02";

#[derive(Error, Debug)]
pub enum LockfileError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid or corrupt zz.lockb header")]
    InvalidHeader,
    #[error("failed to deserialize zz.lockb: {0}")]
    Decode(String),
    #[error("failed to serialize zz.lockb: {0}")]
    Encode(String),
}

#[derive(Debug, Clone, Archive, Serialize, Deserialize)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub tarball_url: String,
    pub integrity: Option<String>,
    pub shasum: Option<String>,
    pub dependencies: Vec<(String, String)>,
    pub peer_dependencies: Vec<(String, String)>,
    pub bin: Vec<(String, String)>,
    pub has_install_script: bool,
}

#[derive(Debug, Clone, Archive, Serialize, Deserialize)]
pub struct LockfileData {
    pub root_specs: Vec<(String, String)>,
    pub root_packages: Vec<(String, String, String)>,
    pub packages: Vec<LockedPackage>,
}

impl LockfileData {
    pub fn from_graph(specs: &[(CompactString, CompactString)], graph: &ResolutionGraph) -> Self {
        let mut root_specs: Vec<(String, String)> = specs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        root_specs.sort_by(|a, b| a.0.cmp(&b.0));

        let mut root_packages: Vec<(String, String, String)> = graph
            .root_packages
            .iter()
            .map(|(k, v)| (k.to_string(), v.name.to_string(), v.version.to_string()))
            .collect();
        root_packages.sort_by(|a, b| a.0.cmp(&b.0));

        let mut packages: Vec<LockedPackage> = graph
            .packages
            .values()
            .map(|pkg| {
                let mut deps: Vec<(String, String)> = pkg
                    .dependencies
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();
                deps.sort_by(|a, b| a.0.cmp(&b.0));

                let mut peers: Vec<(String, String)> = pkg
                    .peer_dependencies
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();
                peers.sort_by(|a, b| a.0.cmp(&b.0));

                let mut bins: Vec<(String, String)> = pkg
                    .bin
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();
                bins.sort_by(|a, b| a.0.cmp(&b.0));

                LockedPackage {
                    name: pkg.id.name.to_string(),
                    version: pkg.id.version.to_string(),
                    tarball_url: pkg.tarball_url.to_string(),
                    integrity: pkg.integrity.as_ref().map(|s| s.to_string()),
                    shasum: pkg.shasum.as_ref().map(|s| s.to_string()),
                    dependencies: deps,
                    peer_dependencies: peers,
                    bin: bins,
                    has_install_script: pkg.has_install_script,
                }
            })
            .collect();

        packages.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.version.cmp(&b.version)));

        Self {
            root_specs,
            root_packages,
            packages,
        }
    }

    pub fn into_graph(self) -> ResolutionGraph {
        let root_packages: FxHashMap<CompactString, PackageId> = self
            .root_packages
            .into_iter()
            .map(|(k, name, version)| {
                (
                    CompactString::new(k),
                    PackageId {
                        name: CompactString::new(name),
                        version: CompactString::new(version),
                    },
                )
            })
            .collect();

        let packages: FxHashMap<PackageId, ResolvedPackage> = self
            .packages
            .into_iter()
            .map(|lp| {
                let id = PackageId {
                    name: CompactString::new(lp.name),
                    version: CompactString::new(lp.version),
                };
                let resolved = ResolvedPackage {
                    id: id.clone(),
                    tarball_url: CompactString::new(lp.tarball_url),
                    integrity: lp.integrity.map(CompactString::new),
                    shasum: lp.shasum.map(CompactString::new),
                    dependencies: lp
                        .dependencies
                        .into_iter()
                        .map(|(k, v)| (CompactString::new(k), CompactString::new(v)))
                        .collect(),
                    optional_dependencies: FxHashMap::default(),
                    peer_dependencies: lp
                        .peer_dependencies
                        .into_iter()
                        .map(|(k, v)| (CompactString::new(k), CompactString::new(v)))
                        .collect(),
                    bin: lp
                        .bin
                        .into_iter()
                        .map(|(k, v)| (CompactString::new(k), CompactString::new(v)))
                        .collect(),
                    has_install_script: lp.has_install_script,
                };
                (id, resolved)
            })
            .collect();

        ResolutionGraph {
            root_packages,
            packages,
        }
    }

    pub fn matches_specs(&self, requested: &[(CompactString, CompactString)]) -> bool {
        let locked_map: FxHashMap<&str, &str> = self
            .root_specs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        requested
            .iter()
            .all(|(name, range)| locked_map.get(name.as_str()) == Some(&range.as_str()))
    }
}

pub fn write_lockfile(path: &Path, data: &LockfileData) -> Result<(), LockfileError> {
    let bytes =
        rkyv::to_bytes::<RkyvError>(data).map_err(|e| LockfileError::Encode(e.to_string()))?;

    let tmp_path = path.with_extension("lockb.tmp");
    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(MAGIC_HEADER)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

pub fn read_lockfile(path: &Path) -> Result<LockfileData, LockfileError> {
    let file = File::open(path)?;
    let mmap = unsafe { Mmap::map(&file)? };

    if mmap.len() < MAGIC_HEADER.len() || &mmap[..MAGIC_HEADER.len()] != MAGIC_HEADER {
        return Err(LockfileError::InvalidHeader);
    }

    let payload = &mmap[MAGIC_HEADER.len()..];
    let data = rkyv::from_bytes::<LockfileData, RkyvError>(payload)
        .map_err(|e| LockfileError::Decode(e.to_string()))?;

    Ok(data)
}
