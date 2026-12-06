use compact_str::CompactString;
use rustc_hash::FxHashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ZZConfig {
    pub registry: CompactString,
    pub scoped_registries: FxHashMap<CompactString, CompactString>,
    pub auth_tokens: FxHashMap<CompactString, CompactString>,
    pub ignore_scripts: bool,
    pub strict_ssl: bool,
    pub cache_dir: Option<PathBuf>,
}

impl Default for ZZConfig {
    fn default() -> Self {
        Self {
            registry: CompactString::const_new("https://registry.npmjs.org"),
            scoped_registries: FxHashMap::default(),
            auth_tokens: FxHashMap::default(),
            ignore_scripts: false,
            strict_ssl: true,
            cache_dir: None,
        }
    }
}

impl ZZConfig {
    /// Load configuration from global (~/.npmrc, ~/.zzrc), project (.npmrc), and environment variables.
    pub fn load(project_root: &Path) -> Self {
        let mut cfg = Self::default();

        if let Some(home) = home_dir() {
            cfg.apply_npmrc_file(&home.join(".npmrc"));
            cfg.apply_npmrc_file(&home.join(".zzrc"));
        }

        cfg.apply_npmrc_file(&project_root.join(".npmrc"));

        if let Ok(reg) = std::env::var("npm_config_registry") {
            if !reg.trim().is_empty() {
                cfg.registry = CompactString::new(reg.trim().trim_end_matches('/'));
            }
        }
        if let Ok(reg) = std::env::var("ZZ_REGISTRY") {
            if !reg.trim().is_empty() {
                cfg.registry = CompactString::new(reg.trim().trim_end_matches('/'));
            }
        }
        if let Ok(cache) = std::env::var("ZZ_CACHE_DIR") {
            if !cache.trim().is_empty() {
                cfg.cache_dir = Some(PathBuf::from(cache.trim()));
            }
        }
        if let Ok(ignore) = std::env::var("npm_config_ignore_scripts") {
            if ignore == "true" || ignore == "1" {
                cfg.ignore_scripts = true;
            }
        }

        cfg
    }

    pub fn registry_for(&self, pkg_name: &str) -> &str {
        if let Some(rest) = pkg_name.strip_prefix('@') {
            if let Some(slash) = rest.find('/') {
                let scope = &pkg_name[..1 + slash];
                if let Some(reg) = self.scoped_registries.get(scope) {
                    return reg.as_str();
                }
            }
        }
        self.registry.as_str()
    }

    pub fn auth_token_for(&self, url: &str) -> Option<&str> {
        let stripped = url
            .strip_prefix("https:")
            .or_else(|| url.strip_prefix("http:"))
            .unwrap_or(url);

        let mut best_match: Option<(&str, &str)> = None;
        for (prefix, token) in &self.auth_tokens {
            if stripped.starts_with(prefix.as_str()) {
                if best_match.is_none_or(|(b, _)| prefix.len() > b.len()) {
                    best_match = Some((prefix.as_str(), token.as_str()));
                }
            }
        }
        best_match.map(|(_, t)| t)
    }

    fn apply_npmrc_file(&mut self, path: &Path) {
        if let Ok(content) = fs::read_to_string(path) {
            self.apply_npmrc_str(&content);
        }
    }

    pub fn apply_npmrc_str(&mut self, content: &str) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }

            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim();
            let val = expand_env_vars(raw_val.trim().trim_matches('"').trim_matches('\''));

            if key == "registry" {
                if !val.is_empty() {
                    self.registry = CompactString::new(val.trim_end_matches('/'));
                }
            } else if let Some(scope) = key.strip_suffix(":registry") {
                if scope.starts_with('@') && !val.is_empty() {
                    self.scoped_registries.insert(
                        CompactString::new(scope),
                        CompactString::new(val.trim_end_matches('/')),
                    );
                }
            } else if let Some(host_prefix) = key.strip_suffix(":_authToken") {
                if !val.is_empty() {
                    self.auth_tokens
                        .insert(CompactString::new(host_prefix), CompactString::new(&val));
                }
            } else if key == "ignore-scripts" {
                self.ignore_scripts = val == "true" || val == "1";
            } else if key == "strict-ssl" {
                self.strict_ssl = val != "false" && val != "0";
            } else if key == "cache" || key == "store-dir" {
                if !val.is_empty() {
                    self.cache_dir = Some(PathBuf::from(val));
                }
            }
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var_name = &after[..end];
            if let Ok(val) = std::env::var(var_name) {
                out.push_str(&val);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_npmrc_and_scoped_registries() {
        let mut cfg = ZZConfig::default();
        cfg.apply_npmrc_str(
            r#"
            # comment
            registry=https://registry.npmmirror.com/
            @myorg:registry=https://npm.pkg.github.com/
            //npm.pkg.github.com/:_authToken=ghp_test123
            ignore-scripts=true
            strict-ssl=false
            "#,
        );
        assert_eq!(cfg.registry.as_str(), "https://registry.npmmirror.com");
        assert_eq!(cfg.registry_for("@myorg/pkg"), "https://npm.pkg.github.com");
        assert_eq!(cfg.registry_for("lodash"), "https://registry.npmmirror.com");
        assert_eq!(
            cfg.auth_token_for("https://npm.pkg.github.com/@myorg/pkg"),
            Some("ghp_test123")
        );
        assert!(cfg.ignore_scripts);
        assert!(!cfg.strict_ssl);
    }
}
