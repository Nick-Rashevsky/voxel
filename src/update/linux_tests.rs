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
