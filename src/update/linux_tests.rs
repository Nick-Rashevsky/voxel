use super::*;
use std::io::{Seek, Write};

fn archive(first: &str, kind: tar::EntryType) -> File {
    let mut tar = tar::Builder::new(vec![]);
    for (i, name) in FILES.lines().enumerate() {
        let mut h = tar::Header::new_ustar();
        let data = if name == ".universal" {
            "1.0.0-rc.2\n"
        } else {
            "binary"
        };
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        let path = if i == 0 {
            first.to_string()
        } else {
            format!("Voxel/{name}")
        };
        h.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        if i == 0 {
            h.set_entry_type(kind);
        }
        h.set_cksum();
        tar.append(&h, data.as_bytes()).unwrap();
    }
    let raw = tar.into_inner().unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&zstd::encode_all(&raw[..], 1).unwrap())
        .unwrap();
    file.rewind().unwrap();
    file
}

#[test]
fn rejects_traversal_links_truncation_and_invalid_structure() {
    use tar::EntryType::*;
    let d = tempfile::tempdir().unwrap();
    for (i, (path, kind)) in [
        ("Voxel/../escaped", Regular),
        ("/tmp/voxel-unexpected", Regular),
        ("Voxel/voxel", Symlink),
        ("Voxel/voxel", Link),
        ("Voxel/other", Regular),
        ("Voxel/voxel", Regular),
    ]
    .into_iter()
    .enumerate()
    {
        let input = archive(path, kind);
        if i == 5 {
            input.set_len(input.metadata().unwrap().len() - 4).unwrap();
        }
        assert!(extract(input, &d.path().join(i.to_string()), "1.0.0-rc.2").is_err());
    }
    assert!(!d.path().join("escaped").exists());
    assert!(
        extract(
            archive("Voxel/voxel", Regular),
            &d.path().join("bad"),
            "1.0.0-rc.3"
        )
        .is_err()
    );
}

fn stage(home: &Path) -> TempDir {
    let dir = tempfile::tempdir_in(home).unwrap();
    extract(
        archive("Voxel/voxel", tar::EntryType::Regular),
        &dir.path().join("Voxel"),
        "1.0.0-rc.2",
    )
    .unwrap();
    dir
}

#[test]
fn exchange_keeps_previous_tree_rolls_back_and_preserves_user_files() {
    for success in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("private.vxl");
        fs::write(&data, b"vault fixture").unwrap();
        let root = home.path().join("Voxel");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("voxel"), "old").unwrap();
        fs::write(root.join("voxel.log"), "log").unwrap();
        fs::create_dir(root.join("themes")).unwrap();
        fs::write(root.join("themes/mine.toml"), "theme").unwrap();
        let dir = stage(home.path());
        let backup = dir.path().join("Voxel/voxel");
        let result = exchange(&root, dir, || {
            assert_eq!(fs::read_to_string(root.join("voxel")).unwrap(), "binary");
            success
        });
        assert_eq!(result.is_ok(), success);
        assert_eq!(
            fs::read_to_string(root.join("voxel")).unwrap(),
            if success { "binary" } else { "old" }
        );
        assert_eq!(
            fs::read_to_string(backup).unwrap(),
            if success { "old" } else { "binary" }
        );
        assert_eq!(fs::read(root.join("voxel.log")).unwrap(), b"log");
        assert_eq!(fs::read(root.join("themes/mine.toml")).unwrap(), b"theme");
        assert_eq!(fs::read(data).unwrap(), b"vault fixture");
    }
}

#[test]
fn refuses_non_universal_read_only_foreign_or_modified_tree() {
    let home = tempfile::tempdir().unwrap();
    let dir = stage(home.path());
    let root = dir.path().join("Voxel");
    let allowed = || eligible(&root, home.path(), "1.0.0-rc.2").is_ok();
    assert!(allowed());
    assert!(eligible(&root, &home.path().join("other"), "1.0.0-rc.2").is_err());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(!allowed());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("/tmp", root.join("link")).unwrap();
    assert!(!allowed());
    fs::remove_file(root.join("link")).unwrap();
    fs::write(root.join("study.dcm"), "synthetic").unwrap();
    assert!(!allowed());
    fs::remove_file(root.join("study.dcm")).unwrap();
    fs::remove_file(root.join(".universal")).unwrap();
    assert!(!allowed());
}

#[test]
fn signed_elf_upgrade_and_failed_launch_restore() -> Result<()> {
    use crate::update::service;
    use std::process::Command;

    let home = tempfile::tempdir()?;
    let root = home.path().join("Voxel");
    fs::create_dir(&root)?;
    fs::create_dir(root.join("themes"))?;
    fs::write(root.join("themes/local.toml"), "synthetic")?;
    fs::write(home.path().join("vault.vxl"), "vault")?;
    let source = home.path().join("probe.c");
    fs::write(
        &source,
        r#"
        #include <string.h>
        int main(int argc, char **argv) {
            return argc != 2 || strcmp(argv[1], "--voxel-check=" VERSION);
        }
    "#,
    )?;
    let build = |path: &Path, version: &str| -> Result<()> {
        ensure!(
            Command::new("cc")
                .arg(&source)
                .arg(format!("-DVERSION=\"{version}\""))
                .arg("-o")
                .arg(path)
                .status()?
                .success()
        );
        Ok(())
    };
    let old = "1.0.0-rc.1";
    let next = "1.0.0-rc.2";
    let exe = root.join("voxel");
    build(&exe, old)?;
    let original = fs::read(&exe)?;
    let candidate = home.path().join("new");
    build(&candidate, next)?;
    for file in FILES.lines().skip(1) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, old)?;
    }
    let launch = |v: &str| {
        Command::new(&exe)
            .arg(format!("--voxel-check={v}"))
            .status()
            .unwrap()
            .success()
    };
    for success in [false, true] {
        eligible(&root, home.path(), old)?;
        assert!(launch(old));
        let mut tar = tar::Builder::new(Vec::new());
        for file in FILES.lines() {
            let bytes = match file {
                "voxel" => fs::read(if success { &candidate } else { &exe })?,
                _ => next.as_bytes().to_vec(),
            };
            let mut h = tar::Header::new_ustar();
            h.set_size(bytes.len() as u64);
            h.set_mode(0o644);
            tar.append_data(&mut h, format!("Voxel/{file}"), &bytes[..])?;
        }
        let bytes = zstd::encode_all(&tar.into_inner()?[..], 1)?;
        let stage = tempfile::tempdir_in(home.path())?;
        let backup = stage.path().join("Voxel/voxel");
        let archive = service::tests::signed_linux_archive(&bytes)?;
        extract(archive, &stage.path().join("Voxel"), next)?;
        assert_eq!(exchange(&root, stage, || launch(next)).is_ok(), success);
        assert!(launch(if success { next } else { old }));
        assert_eq!(fs::read(backup)?, original);
        assert_eq!(fs::read(root.join("themes/local.toml"))?, b"synthetic");
        assert_eq!(fs::read(home.path().join("vault.vxl"))?, b"vault");
    }
    Ok(())
}
