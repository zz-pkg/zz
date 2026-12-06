use anyhow::{Context, Result};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use std::env;
use std::fs;
use std::path::Path;
use tar::Builder;
use zz_core::ZZConfig;

use crate::spinner::{BOLD, GRAY, GREEN, RESET};

pub async fn run_publish(tag: &str, access: &str, dry_run: bool) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let pkg_json_path = cwd.join("package.json");
    let raw = fs::read_to_string(&pkg_json_path)
        .with_context(|| format!("failed to read {}", pkg_json_path.display()))?;
    let pkg_json: Value = serde_json::from_str(&raw)?;

    let name = pkg_json
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("package.json missing \"name\""))?;
    let version = pkg_json
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("package.json missing \"version\""))?;

    let mut tgz_buf = Vec::new();
    {
        let enc = GzEncoder::new(&mut tgz_buf, Compression::default());
        let mut tar = Builder::new(enc);
        append_dir_to_tar(&mut tar, &cwd, &cwd)?;
        tar.finish()?;
    }

    let sha512 = Sha512::digest(&tgz_buf);
    let integrity = format!("sha512-{}", base64_encode(&sha512));
    let tarball_b64 = base64_encode(&tgz_buf);
    let tgz_filename = format!("{}-{}.tgz", name.replace('/', "-"), version);

    if dry_run {
        println!(
            "{GREEN}✔{RESET} Dry run: {BOLD}{name}@{version}{RESET} ({} bytes, {integrity})",
            tgz_buf.len()
        );
        return Ok(());
    }

    let config = ZZConfig::load(&cwd);
    let reg = config.registry_for(name).trim_end_matches('/');
    let encoded_name = name.replace('/', "%2f");
    let url = format!("{reg}/{encoded_name}");

    let token = config
        .auth_token_for(&url)
        .ok_or_else(|| anyhow::anyhow!("no auth token found for {reg} in .npmrc"))?;

    let readme = fs::read_to_string(cwd.join("README.md")).unwrap_or_default();

    let mut version_obj = pkg_json.clone();
    if let Some(obj) = version_obj.as_object_mut() {
        obj.insert("_id".to_string(), json!(format!("{name}@{version}")));
        obj.insert("readme".to_string(), json!(readme));
        obj.insert(
            "dist".to_string(),
            json!({
                "integrity": integrity,
                "tarball": format!("{reg}/{name}/-/{tgz_filename}"),
            }),
        );
    }

    let payload = json!({
        "_id": name,
        "name": name,
        "access": access,
        "readme": readme,
        "dist-tags": { tag: version },
        "versions": { version: version_obj },
        "_attachments": {
            tgz_filename: {
                "content_type": "application/octet-stream",
                "data": tarball_b64,
                "length": tgz_buf.len(),
            }
        }
    });

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(!config.strict_ssl)
        .build()?;
    let res = client
        .put(&url)
        .bearer_auth(token)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("npm-command", "publish")
        .header("User-Agent", concat!("zz/", env!("CARGO_PKG_VERSION")))
        .body(serde_json::to_vec(&payload)?)
        .send()
        .await?;

    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        anyhow::bail!("publish failed ({status}): {body}");
    }

    println!("{GREEN}✔{RESET} Published {BOLD}{name}@{version}{RESET} {GRAY}({tag}){RESET}");
    Ok(())
}

fn append_dir_to_tar<W: std::io::Write>(
    tar: &mut Builder<W>,
    root: &Path,
    dir: &Path,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "node_modules" | ".git" | "target" | "zz.lockb"
        ) {
            continue;
        }
        let rel = path.strip_prefix(root)?;
        let archive_path = Path::new("package").join(rel);
        if path.is_dir() {
            append_dir_to_tar(tar, root, &path)?;
        } else if path.is_file() {
            tar.append_path_with_name(&path, &archive_path)?;
        }
    }
    Ok(())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}
