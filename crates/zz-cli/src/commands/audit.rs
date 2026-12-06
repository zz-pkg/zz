use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::env;
use zz_core::ZZConfig;
use zz_lockfile::read_lockfile;

use crate::spinner::{BOLD, GRAY, GREEN, RED, RESET, YELLOW};

pub async fn run_audit(json_output: bool) -> Result<()> {
    let cwd = env::current_dir().context("failed to read current working directory")?;
    let lockfile_path = cwd.join("zz.lockb");
    if !lockfile_path.exists() {
        anyhow::bail!(
            "no zz.lockb found in {}; run `zz install` first",
            cwd.display()
        );
    }

    let locked = read_lockfile(&lockfile_path)?;
    let mut requires = Map::new();
    let mut dependencies = Map::new();

    for (name, range) in &locked.root_specs {
        requires.insert(name.clone(), Value::String(range.clone()));
    }
    for pkg in &locked.packages {
        let mut pkg_requires = Map::new();
        for (dep_name, dep_range) in &pkg.dependencies {
            pkg_requires.insert(dep_name.clone(), Value::String(dep_range.clone()));
        }
        dependencies.insert(
            pkg.name.clone(),
            json!({
                "version": pkg.version,
                "requires": pkg_requires,
            }),
        );
    }

    let payload = json!({
        "name": "zz-audit",
        "version": "1.0.0",
        "requires": requires,
        "dependencies": dependencies,
    });

    let config = ZZConfig::load(&cwd);
    let reg = config.registry.trim_end_matches('/');
    let url = format!("{reg}/-/npm/v1/security/audits/quick");

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(!config.strict_ssl)
        .build()?;
    let res = client
        .post(&url)
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(&payload)?)
        .send()
        .await?;
    if !res.status().is_success() {
        anyhow::bail!("audit request failed with status {}", res.status());
    }

    let body = res.bytes().await?;
    let report: Value = serde_json::from_slice(&body)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    let advisories = report
        .get("advisories")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    if advisories.is_empty() {
        println!(
            "{GREEN}✔{RESET} No known vulnerabilities found ({} packages audited)",
            locked.packages.len()
        );
        return Ok(());
    }

    println!(
        "{YELLOW}⚠{RESET} Found {BOLD}{}{RESET} advisory/advisories:\n",
        advisories.len()
    );
    for (_, adv) in &advisories {
        let severity = adv
            .get("severity")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let module = adv
            .get("module_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let title = adv.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let url = adv.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let color = match severity {
            "critical" | "high" => RED,
            "moderate" => YELLOW,
            _ => GRAY,
        };
        println!("  {color}[{severity}]{RESET} {BOLD}{module}{RESET}: {title}");
        if !url.is_empty() {
            println!("    {GRAY}{url}{RESET}");
        }
    }
    Ok(())
}
