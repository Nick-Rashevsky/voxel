use super::*;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::json;
use std::{net::TcpListener, thread};

const RC1: &str = "1.0.0-rc.1";
const RC2: &str = "1.0.0-rc.2";
const BODY: &[u8] = b"synthetic release";

fn version(s: &str) -> Version {
    Version::parse(s).unwrap()
}

fn signer() -> (Ed25519KeyPair, String) {
    let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(private.as_ref()).unwrap();
    let public = pair
        .public_key()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    (pair, public)
}

fn manifest() -> serde_json::Value {
    let hash = format!("{:x}", Sha256::digest(BODY));
    json!({"version":RC2,"changes":"Synthetic","artifacts":[
        {"os":"linux","arch":"x86_64","name":format!("Voxel-{RC2}-linux-x64.tar.zst"),"size":BODY.len(),"sha256":hash},
        {"os":"windows","arch":"x86_64","name":format!("Voxel-{RC2}-windows-x64-setup.exe"),"size":BODY.len(),"sha256":hash}
    ]})
}

fn mock(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = thread::spawn(move || {
        let mut requests = vec![];
        for data in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = vec![];
            while !raw.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                raw.push(byte[0]);
            }
            requests.push(String::from_utf8(raw).unwrap());
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            )
            .unwrap();
            stream.write_all(&data).unwrap();
        }
        requests
    });
    (url, task)
}

#[test]
fn rc1_to_rc2_loopback_and_offline() {
    check_upgrade(RC1, RC2, true);
}

#[test]
fn stable_100_to_110() {
    check_upgrade("1.0.0", "1.1.0", false);
    check_upgrade("1.1.0", "1.1.1", false);
}

fn check_upgrade(current: &str, next: &str, prerelease: bool) {
    let (pair, public) = signer();
    let bytes = manifest().to_string().replace(RC2, next).into_bytes();
    let sig = pair.sign(&bytes);
    let list = json!([{"tag_name":format!("v{next}"),"draft":false,"prerelease":prerelease}]);
    let (url, task) = mock(vec![
        list.to_string().into_bytes(),
        bytes,
        sig.as_ref().to_vec(),
        BODY.to_vec(),
    ]);
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let offer = discover(&http, &url, &url, &public, &version(current))
        .unwrap()
        .unwrap();
    assert_eq!(offer.version, version(next));
    let mut buffer = vec![];
    let p = Progress::default();
    fetch(&http, &url, &offer, &p, &mut buffer).unwrap();
    assert_eq!(buffer, BODY);
    assert_eq!(p.bytes.load(Ordering::Relaxed), BODY.len() as u64);
    let requests = task.join().unwrap();
    assert!(requests[1].starts_with(&format!("GET /download/v{next}/manifest.json ")));
    assert!(requests[3].contains(&offer.asset.name));
    assert!(
        requests
            .iter()
            .all(|r| !r.to_lowercase().contains("authorization:"))
    );
    assert!(discover(&http, &url, &url, &public, &version(current)).is_err());
    assert!(client().unwrap().get(&url).send().is_err());
}

#[test]
fn stable_prerelease_and_precedence() {
    let data = json!([
        {"tag_name":"v1.0.1","draft":true,"prerelease":false},
        {"tag_name":"v2.0.0-rc.1","draft":false,"prerelease":true},
        {"tag_name":"v1.0.0","draft":false,"prerelease":false},
        {"tag_name":"v3.0.0","draft":false,"prerelease":true}
    ])
    .to_string();
    assert_eq!(select(data.as_bytes(), &version("1.0.0")).unwrap(), None);
    assert_eq!(
        select(data.as_bytes(), &version("0.9.9")).unwrap(),
        Some(version("1.0.0"))
    );
    assert!(newer(&version(RC2), &version("1.0.0")));
    assert!(newer(&version(RC2), &version("1.0.0-rc.10")));
    assert!(!newer(&version("1.0.0"), &version("1.0.0+build")));
    assert!(!newer(&version("1.0.0"), &version(RC2)));
}

#[test]
fn signature_rotation_substitution_and_downgrade() {
    assert!(KEYS.lines().count() > 0 && KEYS.lines().all(|k| key(k).is_ok()));
    let (pair, k) = signer();
    let bytes = manifest().to_string();
    let b = bytes.as_bytes();
    let sig = pair.sign(b);
    let check = |bytes: &[u8], sig: &[u8], keys: &str, current: &str| {
        authenticate(
            bytes,
            sig,
            keys,
            &version(current),
            &version(RC2),
            "windows",
        )
    };
    assert!(check(b, sig.as_ref(), KEYS, RC1).is_err());
    assert!(check(b, &[0; 64], &k, RC1).is_err());
    assert!(check(b, sig.as_ref(), &k, "1.0.0").is_err());
    assert!(
        check(b, sig.as_ref(), &format!("{KEYS}\n{k}"), RC1)
            .unwrap()
            .asset
            .name
            .ends_with(".exe")
    );
    for (before, after) in [
        ("linux", "windows"),
        ("x86_64", "arm64"),
        (RC2, RC1),
        ("Voxel-", "../"),
    ] {
        let bad = bytes.replacen(before, after, 1);
        assert!(check(bad.as_bytes(), pair.sign(bad.as_bytes()).as_ref(), &k, RC1).is_err());
    }
}

#[test]
fn truncated_oversized_cancelled_or_bad_hash() {
    let asset: Asset = serde_json::from_value(manifest()["artifacts"][0].clone()).unwrap();
    for data in [&BODY[1..], &[0; 17][..], &[0; 18][..]] {
        assert!(transfer(data, std::io::sink(), &asset, &Progress::default()).is_err());
    }
    let p = Progress::default();
    p.cancel.store(true, Ordering::Relaxed);
    let mut buf = vec![];
    assert!(transfer(BODY, &mut buf, &asset, &p).is_err() && buf.is_empty());
    #[cfg(target_os = "linux")]
    assert!(
        transfer(
            BODY,
            std::fs::File::create("/dev/full").unwrap(),
            &asset,
            &Progress::default()
        )
        .is_err()
    );
}

#[cfg(target_os = "linux")]
pub(in crate::update) fn signed_linux_archive(body: &[u8]) -> Result<std::fs::File> {
    use std::io::Seek;
    let (pair, public) = signer();
    let mut m = manifest();
    m["artifacts"][0]["size"] = json!(body.len());
    m["artifacts"][0]["sha256"] = json!(format!("{:x}", Sha256::digest(body)));
    let bytes = serde_json::to_vec(&m)?;
    let sig = pair.sign(&bytes);
    let list = json!([{"tag_name":"v1.0.0-rc.2","draft":false,"prerelease":true}]);
    let (url, task) = mock(vec![
        serde_json::to_vec(&list)?,
        bytes,
        sig.as_ref().to_vec(),
        body.to_vec(),
    ]);
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let offer = discover(&http, &url, &url, &public, &version(RC1))?.unwrap();
    let mut file = tempfile::tempfile()?;
    fetch(&http, &url, &offer, &Progress::default(), &file)?;
    task.join().unwrap();
    file.rewind()?;
    transfer(&file, std::io::sink(), &offer.asset, &Progress::default())?;
    file.rewind()?;
    Ok(file)
}
