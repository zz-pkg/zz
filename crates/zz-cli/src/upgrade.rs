use anyhow::{Context, Result, ensure};
use reqwest::Client;
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Cursor, Write};
use std::path::PathBuf;
use std::time::Duration;

const LATEST_RELEASE: &str = "https://api.github.com/repos/zz-pkg/zz/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

fn client(timeout: Duration) -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .user_agent(concat!("zz/", env!("CARGO_PKG_VERSION")))
        .timeout(timeout)
        .build()?)
}

async fn latest_release(client: &Client) -> Result<Value> {
    let response = client
        .get(LATEST_RELEASE)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("could not check GitHub for a ZZ release")?;
    ensure!(
        response.status() != reqwest::StatusCode::NOT_FOUND,
        "no stable ZZ release is available on GitHub"
    );
    let body = response.error_for_status()?.bytes().await?;
    let release = serde_json::from_slice(&body).context("invalid GitHub release response")?;
    Ok(release)
}

fn release_version(release: &Value) -> Result<Version> {
    let tag = release["tag_name"]
        .as_str()
        .context("missing release tag")?;
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).context("invalid ZZ release version")
}

fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo provides a valid semantic version")
}

pub async fn available_update() -> Option<Version> {
    let cache = dirs::cache_dir().map(|dir| dir.join("zz").join("latest-version"));
    let cached = cache.as_ref().and_then(|path| {
        let age = path.metadata().ok()?.modified().ok()?.elapsed().ok()?;
        if age >= CHECK_INTERVAL {
            return None;
        }
        Version::parse(fs::read_to_string(path).ok()?.trim()).ok()
    });

    let latest = match cached {
        Some(version) => version,
        None => {
            let client = client(Duration::from_secs(1)).ok()?;
            let release = latest_release(&client).await.ok()?;
            let version = release_version(&release).ok()?;
            if let Some(path) = cache {
                let _ = cache_version(path, &version);
            }
            version
        }
    };
    latest
        .cmp_precedence(&current_version())
        .is_gt()
        .then_some(latest)
}

fn cache_version(path: PathBuf, version: &Version) -> Result<()> {
    let dir = path.parent().context("missing cache directory")?;
    fs::create_dir_all(dir)?;
    let mut entry = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(entry, "{version}")?;
    entry.persist(path)?;
    Ok(())
}

pub async fn run() -> Result<()> {
    let client = client(Duration::from_secs(60))?;
    let release = latest_release(&client).await?;
    let latest = release_version(&release)?;
    let current = current_version();
    if !latest.cmp_precedence(&current).is_gt() {
        println!("ZZ {current} is already up to date.");
        return Ok(());
    }

    let name = asset_name()?;
    let asset = release["assets"]
        .as_array()
        .and_then(|assets| {
            assets
                .iter()
                .find(|asset| asset["name"].as_str() == Some(&name))
        })
        .with_context(|| format!("ZZ {latest} does not provide {name}"))?;
    let url = asset["browser_download_url"]
        .as_str()
        .context("missing release asset URL")?;
    let archive = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    if let Some(digest) = asset["digest"].as_str() {
        let actual = format!("sha256:{}", hex::encode(Sha256::digest(&archive)));
        ensure!(digest == actual, "release archive checksum mismatch");
    }

    let mut staged = tempfile::NamedTempFile::new()?;
    unpack(&archive, staged.as_file_mut()).context("could not extract the ZZ binary")?;
    ensure!(
        staged.as_file().metadata()?.len() > 0,
        "release binary is empty"
    );
    let staged = staged.into_temp_path();
    self_replace::self_replace(&staged).context("could not replace the running ZZ executable")?;
    println!("Upgraded ZZ from {current} to {latest}.");
    Ok(())
}

fn asset_name() -> Result<String> {
    let platform = match std::env::consts::OS {
        "linux" if cfg!(target_env = "musl") => "linux-musl",
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        os => anyhow::bail!("ZZ upgrades are unavailable on {os}"),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        arch => anyhow::bail!("ZZ upgrades are unavailable for {arch}"),
    };
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    Ok(format!("zz-{platform}-{arch}.{extension}"))
}

#[cfg(windows)]
fn unpack(bytes: &[u8], output: &mut fs::File) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut entry = archive.by_name("zz.exe")?;
    ensure!(
        entry.is_file() && !entry.is_symlink(),
        "invalid ZZ archive entry"
    );
    io::copy(&mut entry, output)?;
    Ok(())
}

#[cfg(not(windows))]
fn unpack(bytes: &[u8], output: &mut fs::File) -> Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(Cursor::new(bytes)));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() == std::path::Path::new("zz")
            && entry.header().entry_type().is_file()
        {
            io::copy(&mut entry, output)?;
            return Ok(());
        }
    }
    anyhow::bail!("release archive is missing the ZZ executable");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn extracts_the_binary_from_a_release_archive() -> Result<()> {
        let binary = b"ZZ release binary";
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        header.set_size(binary.len() as u64);
        archive.append_data(&mut header, "zz", &binary[..])?;
        let bytes = archive.into_inner()?.finish()?;

        let mut staged = tempfile::NamedTempFile::new()?;
        unpack(&bytes, staged.as_file_mut())?;
        assert_eq!(fs::read(staged.path())?, binary);
        assert!(unpack(b"invalid archive", staged.as_file_mut()).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn extracts_the_binary_from_a_release_archive() -> Result<()> {
        let binary = b"ZZ release binary";
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        archive.start_file("zz.exe", options)?;
        archive.write_all(binary)?;
        let bytes = archive.finish()?.into_inner();

        let mut staged = tempfile::NamedTempFile::new()?;
        unpack(&bytes, staged.as_file_mut())?;
        assert_eq!(fs::read(staged.path())?, binary);
        assert!(unpack(b"invalid archive", staged.as_file_mut()).is_err());
        Ok(())
    }
}
