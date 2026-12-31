//! Checks the return code of the binary.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn create_crate(name: &str, manifest: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    fs::write(dir.join("src/lib.rs"), "").unwrap();
    dir
}

fn return_code(args: &[&str], path: &Path) -> Option<i32> {
    Command::new(env!("CARGO_BIN_EXE_cargo-machete"))
        .args(args)
        .arg(path)
        .status()
        .unwrap()
        .code()
}

#[test]
fn test_crate_that_cannot_be_analyzed() {
    let path = create_crate("broken-manifest", "[package]\n");
    assert_eq!(return_code(&[], &path), Some(2));
}

#[test]
fn test_locked() {
    let path = create_crate("no-lock-file", "[package]\nname = \"no-lock-file\"\n");
    let lock_file = path.join("Cargo.lock");

    assert_eq!(
        return_code(&["--with-metadata", "--locked"], &path),
        Some(2)
    );
    assert!(!lock_file.exists());

    assert_eq!(return_code(&["--with-metadata"], &path), Some(0));
    assert!(lock_file.exists());
}
