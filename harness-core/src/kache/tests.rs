use super::*;
use std::os::unix::fs::PermissionsExt;

/// A fresh folder for test `name`, standing in for the home folder.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("harness-kache-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A folder holding a `kache` that only succeeds, standing in for the real one.
fn fake_kache(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let kache = bin.join("kache");
    std::fs::write(&kache, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&kache, std::fs::Permissions::from_mode(0o755)).unwrap();
    kache
}

#[test]
fn with_kache_on_the_path_cargo_gets_it_as_its_compiler_wrapper() {
    let home = scratch("wrapper");
    let kache = fake_kache(&home);
    let path = format!("/nowhere:{}", kache.parent().unwrap().display());
    wire(&home, &path);
    let text = std::fs::read_to_string(config_file(&home)).unwrap();
    assert_eq!(text, format!("{MARK}\n[build]\nrustc-wrapper = \"{}\"\n", kache.display()));
}

#[test]
fn without_kache_the_config_harness_wrote_goes() {
    let home = scratch("goes");
    let kache = fake_kache(&home);
    wire(&home, &kache.parent().unwrap().to_string_lossy());
    wire(&home, "/nowhere");
    assert!(!config_file(&home).exists());
}

#[test]
fn a_config_the_user_wrote_stays_as_it_is() {
    let home = scratch("user");
    let kache = fake_kache(&home);
    let file = config_file(&home);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "[build]\njobs = 4\n").unwrap();
    wire(&home, &kache.parent().unwrap().to_string_lossy());
    wire(&home, "/nowhere");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "[build]\njobs = 4\n");
}

#[test]
fn sandboxed_builds_reach_the_store_and_the_sockets_of_kache() {
    let home = Path::new("/Users/u");
    assert_eq!(writable_paths(home), [PathBuf::from("/Users/u/Library/Caches/kache"), PathBuf::from("/Users/u/Library/Logs/kache")]);
    assert_eq!(socket_paths(home), [PathBuf::from("/Users/u/Library/Caches/kache/ipc/d.sock"), PathBuf::from("/Users/u/Library/Caches/kache/ipc/d.ctl")]);
}
