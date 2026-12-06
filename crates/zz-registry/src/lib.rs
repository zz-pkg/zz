use compact_str::CompactString;
use dashmap::DashMap;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use rustc_hash::FxHashMap;
use serde::Deserialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use thiserror::Error;
use tokio::sync::OnceCell;

#[derive(Error, Debug)]
pub enum RegistryError {
    #[error("HTTP request failed for {pkg}: {source}")]
    Http {
        pkg: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("registry returned status {status} for {pkg}")]
    Status { pkg: String, status: u16 },
    #[error("failed to parse metadata for {pkg}: {source}")]
    Parse {
        pkg: String,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Debug, Deserialize, Clone)]
pub struct AbbreviatedPackument {
    pub name: CompactString,
    #[serde(rename = "dist-tags", default)]
    pub dist_tags: FxHashMap<CompactString, CompactString>,
    #[serde(default)]
    pub versions: FxHashMap<CompactString, AbbreviatedVersion>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct PeerDependencyMeta {
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AbbreviatedVersion {
    pub name: CompactString,
    pub version: CompactString,
    #[serde(default)]
    pub dependencies: FxHashMap<CompactString, CompactString>,
    #[serde(rename = "optionalDependencies", default)]
    pub optional_dependencies: FxHashMap<CompactString, CompactString>,
    #[serde(rename = "peerDependencies", default)]
    pub peer_dependencies: FxHashMap<CompactString, CompactString>,
    #[serde(rename = "peerDependenciesMeta", default)]
    pub peer_dependencies_meta: FxHashMap<CompactString, PeerDependencyMeta>,
    #[serde(default)]
    pub os: Vec<CompactString>,
    #[serde(default)]
    pub cpu: Vec<CompactString>,
    #[serde(default)]
    pub libc: Vec<CompactString>,
    #[serde(default, deserialize_with = "deserialize_bin")]
    pub bin: FxHashMap<CompactString, CompactString>,
    #[serde(rename = "hasInstallScript", default)]
    pub has_install_script: bool,
    pub dist: DistInfo,
}

impl AbbreviatedVersion {
    pub fn matches_current_platform(&self) -> bool {
        matches_platform_list(&self.os, current_npm_os())
            && matches_platform_list(&self.cpu, current_npm_cpu())
            && matches_platform_list(&self.libc, current_npm_libc())
    }
}

fn current_npm_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "freebsd") {
        "freebsd"
    } else if cfg!(target_os = "openbsd") {
        "openbsd"
    } else {
        std::env::consts::OS
    }
}

fn current_npm_cpu() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "ia32"
    } else if cfg!(target_arch = "arm") {
        "arm"
    } else {
        std::env::consts::ARCH
    }
}

fn current_npm_libc() -> &'static str {
    if cfg!(target_env = "musl") {
        "musl"
    } else if cfg!(target_os = "linux") {
        "glibc"
    } else {
        ""
    }
}

fn matches_platform_list(list: &[CompactString], current: &str) -> bool {
    if list.is_empty() || current.is_empty() {
        return true;
    }
    let mut has_positive = false;
    let mut matched_positive = false;
    for entry in list {
        if let Some(neg) = entry.strip_prefix('!') {
            if neg == current {
                return false;
            }
        } else {
            has_positive = true;
            if entry.as_str() == current {
                matched_positive = true;
            }
        }
    }
    !has_positive || matched_positive
}

#[derive(Debug, Deserialize, Clone)]
pub struct DistInfo {
    pub tarball: CompactString,
    pub shasum: Option<CompactString>,
    pub integrity: Option<CompactString>,
}

fn deserialize_bin<'de, D>(
    deserializer: D,
) -> Result<FxHashMap<CompactString, CompactString>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BinField {
        Single(CompactString),
        Map(FxHashMap<CompactString, CompactString>),
    }

    match Option::<BinField>::deserialize(deserializer)? {
        Some(BinField::Single(path)) => {
            let mut map = FxHashMap::default();
            map.insert(CompactString::const_new("__default__"), path);
            Ok(map)
        }
        Some(BinField::Map(map)) => Ok(map),
        None => Ok(FxHashMap::default()),
    }
}

pub struct RegistryClient {
    client: reqwest::Client,
    config: zz_core::ZZConfig,
    cache: DashMap<CompactString, Arc<OnceCell<Arc<AbbreviatedPackument>>>>,
    debug_resolve_ns: AtomicU64,
    debug_requests: AtomicU64,
}

impl RegistryClient {
    pub fn new(registry_url: impl Into<CompactString>) -> Result<Self, reqwest::Error> {
        let mut config = zz_core::ZZConfig::default();
        config.registry = registry_url.into();
        Self::from_config(config)
    }

    pub fn from_config(config: zz_core::ZZConfig) -> Result<Self, reqwest::Error> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.npm.install-v1+json"),
        );

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .danger_accept_invalid_certs(!config.strict_ssl)
            // The npm CDN advertises a small HTTP/2 stream limit, which makes
            // multiplexed tarball downloads much slower than plain HTTP/1.1
            // connections in parallel.
            .http1_only()
            .pool_max_idle_per_host(64)
            .tcp_nodelay(true)
            .build()?;

        Ok(Self {
            client,
            config,
            cache: DashMap::new(),
            debug_resolve_ns: AtomicU64::new(0),
            debug_requests: AtomicU64::new(0),
        })
    }

    pub async fn get_packument(
        &self,
        pkg_name: &str,
    ) -> Result<Arc<AbbreviatedPackument>, RegistryError> {
        let key = CompactString::new(pkg_name);
        let cell = self
            .cache
            .entry(key)
            .or_insert_with(|| Arc::new(OnceCell::new()))
            .clone();

        cell.get_or_try_init(|| async {
            let encoded = encode_package_name(pkg_name);
            let reg = self.config.registry_for(pkg_name).trim_end_matches('/');
            let url = format!("{}/{}", reg, encoded);

            let mut req = self.client.get(&url);
            if let Some(token) = self.config.auth_token_for(&url) {
                req = req.bearer_auth(token);
            }

            let res = req.send().await.map_err(|source| RegistryError::Http {
                pkg: pkg_name.to_string(),
                source,
            })?;

            let status = res.status().as_u16();
            if !res.status().is_success() {
                return Err(RegistryError::Status {
                    pkg: pkg_name.to_string(),
                    status,
                });
            }

            let bytes = res.bytes().await.map_err(|source| RegistryError::Http {
                pkg: pkg_name.to_string(),
                source,
            })?;

            let parsed: AbbreviatedPackument =
                serde_json::from_slice(&bytes).map_err(|source| RegistryError::Parse {
                    pkg: pkg_name.to_string(),
                    source,
                })?;

            Ok(Arc::new(parsed))
        })
        .await
        .cloned()
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.client
    }
}

fn encode_package_name(name: &str) -> String {
    if let Some(rest) = name.strip_prefix('@') {
        format!("@{}", rest.replace('/', "%2F"))
    } else {
        name.replace('/', "%2F")
    }
}
