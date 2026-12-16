use anyhow::{Result, ensure};
use reqwest::blocking::Client;
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

pub(super) const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");
const API: &str = "https://api.github.com/repos/Nick-Rashevsky/voxel/releases?per_page=100";
const KEYS: &str = include_str!("../../packaging/update-keys.hex");
const MAX_SIZE: u64 = 512 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    prerelease: bool,
    draft: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: String,
    changes: String,
    artifacts: Vec<Asset>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Asset {
    os: String,
    arch: String,
    name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone)]
pub(super) struct Offer {
    pub version: Version,
    pub changes: String,
    pub asset: Asset,
}

#[derive(Default)]
pub(super) struct Progress {
    pub cancel: AtomicBool,
    pub bytes: AtomicU64,
}

fn newer(current: &Version, next: &Version) -> bool {
    next.build.is_empty()
        && (!current.pre.is_empty() || next.pre.is_empty())
        && next.cmp_precedence(current).is_gt()
}

fn select(data: &[u8], current: &Version) -> Result<Option<Version>> {
    let list: Vec<Release> = serde_json::from_slice(data)?;
    Ok(list
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let v = Version::parse(r.tag_name.strip_prefix('v')?).ok()?;
            (r.prerelease == !v.pre.is_empty() && newer(current, &v)).then_some(v)
        })
        .max())
}

fn key(line: &str) -> Result<[u8; 32]> {
    ensure!(line.len() == 64 && line.is_ascii());
    let mut bytes = [0; 32];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&line[2 * i..2 * i + 2], 16)?;
    }
    Ok(bytes)
}

fn authenticate(
    bytes: &[u8],
    sig: &[u8],
    keys: &str,
    current: &Version,
    tag: &Version,
    platform: &str,
) -> Result<Offer> {
    ensure!(
        keys.lines()
            .filter_map(|s| key(s).ok())
            .any(|k| UnparsedPublicKey::new(&ED25519, k)
                .verify(bytes, sig)
                .is_ok()),
        "signature"
    );
    let manifest: Manifest = serde_json::from_slice(bytes)?;
    ensure!(manifest.version == tag.to_string() && newer(current, tag));
    ensure!(manifest.artifacts.len() == 2 && !manifest.changes.trim().is_empty());
    for (os, suffix) in [
        ("linux", "linux-x64.tar.zst"),
        ("windows", "windows-x64-setup.exe"),
    ] {
        let asset = manifest
            .artifacts
            .iter()
            .find(|a| a.os == os)
            .ok_or_else(|| anyhow::anyhow!("platform"))?;
        ensure!(asset.arch == "x86_64" && asset.name == format!("Voxel-{tag}-{suffix}"));
        ensure!((1..=MAX_SIZE).contains(&asset.size) && key(&asset.sha256).is_ok());
    }
    let asset = manifest
        .artifacts
        .into_iter()
        .find(|a| a.os == platform)
        .ok_or_else(|| anyhow::anyhow!("unsupported"))?;
    Ok(Offer {
        version: tag.clone(),
        changes: manifest.changes,
        asset,
    })
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .user_agent("Voxel-Update")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() < 5
                && url.scheme() == "https"
                && matches!(
                    url.host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.follow()
            } else {
                attempt.error("untrusted redirect or redirect limit")
            }
        }))
        .build()?)
}

fn small(client: &Client, url: &str, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    client
        .get(url)
        .send()?
        .error_for_status()?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max);
    Ok(bytes)
}

pub(super) fn check() -> Result<Option<Offer>> {
    ensure!(cfg!(target_arch = "x86_64"));
    discover(
        &client()?,
        API,
        RELEASES,
        KEYS,
        &Version::parse(crate::i18n::VERSION)?,
    )
}

fn discover(
    client: &Client,
    api: &str,
    base: &str,
    keys: &str,
    current: &Version,
) -> Result<Option<Offer>> {
    let data = small(client, api, 4 * 1024 * 1024)?;
    let Some(tag) = select(&data, current)? else {
        return Ok(None);
    };
    let url = format!("{base}/download/v{tag}/manifest.json");
    let bytes = small(client, &url, 65536)?;
    let sig = small(client, &format!("{url}.sig"), 64)?;
    Ok(Some(authenticate(
        &bytes,
        &sig,
        keys,
        current,
        &tag,
        std::env::consts::OS,
    )?))
}

pub(super) fn download(offer: &Offer, progress: &Progress, out: impl Write) -> Result<()> {
    fetch(&client()?, RELEASES, offer, progress, out)
}

fn fetch(
    client: &Client,
    base: &str,
    offer: &Offer,
    progress: &Progress,
    out: impl Write,
) -> Result<()> {
    let url = format!("{base}/download/v{}/{}", offer.version, offer.asset.name);
    let response = client
        .get(url)
        .timeout(Duration::from_secs(600))
        .send()?
        .error_for_status()?;
    ensure!(
        response
            .content_length()
            .is_none_or(|s| s == offer.asset.size)
    );
    transfer(response, out, &offer.asset, progress)
}

pub(super) fn transfer(
    mut input: impl Read,
    mut out: impl Write,
    asset: &Asset,
    progress: &Progress,
) -> Result<()> {
    let mut hash = Sha256::new();
    let mut count = 0;
    let mut buf = [0; 65536];
    loop {
        ensure!(!progress.cancel.load(Ordering::Relaxed), "cancelled");
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        ensure!(count <= asset.size);
        out.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        progress.bytes.store(count, Ordering::Relaxed);
    }
    ensure!(count == asset.size && format!("{:x}", hash.finalize()) == asset.sha256);
    out.flush()?;
    Ok(())
}

#[cfg(test)]
#[path = "service_tests.rs"]
pub(super) mod tests;
