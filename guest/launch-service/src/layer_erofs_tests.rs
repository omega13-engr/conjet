//! Explicit disposable-Linux checks. The normal suite must never mount or
//! manipulate the host's loop devices. Each selected case is deadline-bounded
//! by the external runner and uses a private QA filesystem.
use super::*;
use crate::layer_erofs::{self, Tools};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;

const CONFIG: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TAR: &str = "application/vnd.oci.image.layer.v1.tar";

#[test]
#[ignore = "requires the pinned external single-layer PostgreSQL creation fixture"]
fn single_layer_creation_fixture() {
    let mut fixture = Fixture::new();
    let store = fixture.store();
    let mut input = File::open("/qa/erofs/input.tar").unwrap();
    let size = input.metadata().unwrap().len();
    let digest = "sha256:ea8fef61b3c440eb7c7fa799c6f33b546e2a0a7698bbfcd90ef834dde3c07350";
    let chain = store
        .prepare_stream(
            Preparation {
                parent: None,
                diff_id: digest,
                blob: digest,
                media_type: TAR,
                config: CONFIG,
            },
            &mut input,
            size,
            &|| Ok(()),
        )
        .unwrap();
    fixture.chains.push(chain.clone());
    assert!(store.contains(&chain, CONFIG).unwrap());
    crate::layer_views::publish(&store, &chain).unwrap();
    let root = crate::layer_views::directory(&chain).unwrap().join("root");
    assert!(root.join("usr").is_dir());
    fixture.cleanup().unwrap();
}

#[test]
#[ignore = "requires explicit disposable shipping-kernel QA engine"]
fn unavailable_kernel_uses_raw_fallback() {
    assert!(
        !fs::read_to_string("/proc/filesystems")
            .unwrap()
            .lines()
            .any(|line| line.split_whitespace().last() == Some("erofs"))
    );
    assert!(Tools::from_boot().unwrap().is_none());
    let mut fixture = Fixture::new();
    let store = Store::open(fixture.dir.path().join("store")).unwrap();
    let chain = fixture.layer(&store, None, &[("proof", b'0', "raw fallback")]);
    assert!(store.contains(&chain, CONFIG).unwrap());
    assert_eq!(
        fs::read(store.snapshot(&chain).unwrap().join("root/proof")).unwrap(),
        b"raw fallback"
    );
    assert!(
        !store
            .snapshot(&chain)
            .unwrap()
            .join(layer_erofs::IMAGE)
            .exists()
    );
    fixture.cleanup().unwrap();
}

struct Fixture {
    dir: tempfile::TempDir,
    chains: Vec<String>,
    writable: Option<PathBuf>,
}

impl Fixture {
    fn new() -> Self {
        assert_eq!(std::env::var("CONJET_EROFS_QA").unwrap(), "/qa/erofs");
        assert_eq!(unsafe { libc::geteuid() }, 0);
        fs::create_dir_all("/qa/erofs").unwrap();
        fs::create_dir_all("/run/conjet").unwrap();
        Self {
            dir: tempfile::tempdir_in("/qa/erofs").unwrap(),
            chains: Vec::new(),
            writable: None,
        }
    }
    fn store(&self) -> Store {
        let mut store = Store::open(self.dir.path().join("store")).unwrap();
        store.enable_erofs(Tools {
            mkfs: "/etc/conjet/mkfs.erofs".into(),
            fsck: "/etc/conjet/fsck.erofs".into(),
        });
        store
    }
    fn layer(
        &mut self,
        store: &Store,
        parent: Option<&str>,
        entries: &[(&str, u8, &str)],
    ) -> String {
        let mut archive = tar::Builder::new(Vec::new());
        for &(path, kind, data) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(tar::EntryType::new(kind));
            header.set_uid(23);
            header.set_gid(45);
            header.set_mode(if kind == b'5' { 0o750 } else { 0o640 });
            if matches!(kind, b'1' | b'2') {
                header.set_link_name(data).unwrap();
            }
            let bytes = if kind == b'0' { data.as_bytes() } else { &[] };
            header.set_size(bytes.len() as u64);
            archive.append_data(&mut header, path, bytes).unwrap();
        }
        let bytes = archive.into_inner().unwrap();
        let hash = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        let chain = store
            .prepare_stream(
                Preparation {
                    parent,
                    diff_id: &hash,
                    blob: &hash,
                    media_type: TAR,
                    config: CONFIG,
                },
                &mut bytes.as_slice(),
                bytes.len() as u64,
                &|| Ok(()),
            )
            .unwrap();
        self.chains.push(chain.clone());
        chain
    }
    fn cleanup(&mut self) -> anyhow::Result<()> {
        if let Some(path) = &self.writable {
            let name = CString::new(path.as_os_str().as_bytes())?;
            ensure!(
                unsafe { libc::umount2(name.as_ptr(), 0) } == 0,
                "unmount private writable overlay"
            );
            self.writable = None;
        }
        for chain in self.chains.iter().rev() {
            crate::layer_views::remove(chain)?;
        }
        for chain in self.chains.iter().rev() {
            layer_erofs::mounts::remove(chain)?;
        }
        self.chains.clear();
        Ok(())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("EROFS fixture cleanup failed: {error:#}");
        }
    }
}

#[test]
#[ignore = "requires explicit disposable root Linux EROFS QA engine"]
fn artifact_mount_identity_links_modes_and_remount() {
    // Native deliberately has no global sysfs mount. Capability detection must
    // use registered kernel facilities rather than requiring that extra mount.
    assert_eq!(unsafe { libc::umount2(c"/sys".as_ptr(), 0) }, 0);
    assert!(Tools::from_boot().unwrap().is_some());
    let mut fixture = Fixture::new();
    let store = fixture.store();
    let chain = fixture.layer(
        &store,
        None,
        &[
            ("dir", b'5', ""),
            ("dir/file", b'0', "payload"),
            ("dir/alias", b'1', "dir/file"),
            ("link", b'2', "dir/file"),
        ],
    );
    let snapshot = store.snapshot(&chain).unwrap();
    assert_eq!(store.used_bytes(), allocated(&store.root).unwrap());
    let mounted = layer_erofs::mounts::attach(&snapshot, &chain)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read(mounted.join("link")).unwrap(), b"payload");
    let file = mounted.join("dir/file").metadata().unwrap();
    assert_eq!(
        file.ino(),
        mounted.join("dir/alias").metadata().unwrap().ino()
    );
    assert_eq!(
        (file.uid(), file.gid(), file.mode() & 0o777),
        (
            crate::spec::UID_BASE + 23,
            crate::spec::GID_BASE + 45,
            0o640
        )
    );
    assert_eq!(
        mounted.join("dir").metadata().unwrap().mode() & 0o777,
        0o750
    );
    assert!(fs::write(mounted.join("new"), b"forbidden").is_err());
    assert_eq!(
        layer_erofs::mounts::attach(&snapshot, &chain)
            .unwrap()
            .unwrap(),
        mounted
    );
    crate::layer_views::publish(&store, &chain).unwrap();
    let view = crate::layer_views::directory(&chain).unwrap().join("root");
    assert_eq!(fs::read(view.join("dir/file")).unwrap(), b"payload");
    assert!(fs::write(view.join("forbidden"), b"no").is_err());
    crate::layer_views::remove(&chain).unwrap();
    layer_erofs::mounts::remove(&chain).unwrap();
    drop(store);
    let reopened = Store::open(fixture.dir.path().join("store")).unwrap();
    assert!(reopened.contains(&chain, CONFIG).unwrap());
    let mounted = layer_erofs::mounts::attach(&snapshot, &chain)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read(mounted.join("dir/alias")).unwrap(), b"payload");
    fixture.cleanup().unwrap();
    fs::write(snapshot.join(layer_erofs::IMAGE), [0; 4096]).unwrap();
    assert!(reopened.contains(&chain, CONFIG).is_err()); // raw fallback also fails closed
    fs::remove_file(snapshot.join(layer_erofs::IMAGE)).unwrap();
    fs::remove_file(snapshot.join(layer_erofs::RECEIPT)).unwrap();
    assert!(reopened.contains(&chain, CONFIG).is_err()); // deleting both is not a cache miss
}

#[test]
#[ignore = "requires explicit disposable root Linux EROFS QA engine"]
fn layer_semantics_under_private_writable_overlay() {
    let mut fixture = Fixture::new();
    let store = fixture.store();
    let parent = fixture.layer(
        &store,
        None,
        &[
            ("removed", b'0', "old"),
            ("dir/old", b'0', "old"),
            ("replace", b'0', "file"),
            ("kept", b'0', "base"),
        ],
    );
    let child = fixture.layer(
        &store,
        Some(&parent),
        &[
            (".wh.removed", b'0', ""),
            ("dir/.wh..wh..opq", b'0', ""),
            ("dir/new", b'0', "new"),
            ("replace", b'5', ""),
            ("replace/child", b'0', "child"),
        ],
    );
    crate::layer_views::publish(&store, &child).unwrap();
    let lower = crate::layer_views::directory(&child).unwrap().join("root");
    assert!(!lower.join("removed").exists());
    assert!(!lower.join("dir/old").exists());
    assert_eq!(fs::read(lower.join("dir/new")).unwrap(), b"new");
    assert_eq!(fs::read(lower.join("replace/child")).unwrap(), b"child");
    for name in ["upper", "work", "merged"] {
        fs::create_dir(fixture.dir.path().join(name)).unwrap();
    }
    let target = fixture.dir.path().join("merged");
    let options = CString::new(format!(
        "lowerdir={},upperdir={},workdir={},userxattr",
        lower.display(),
        fixture.dir.path().join("upper").display(),
        fixture.dir.path().join("work").display()
    ))
    .unwrap();
    let name = CString::new(target.as_os_str().as_bytes()).unwrap();
    assert_eq!(
        unsafe {
            libc::mount(
                c"overlay".as_ptr(),
                name.as_ptr(),
                c"overlay".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                options.as_ptr().cast(),
            )
        },
        0,
        "{}",
        io::Error::last_os_error()
    );
    fixture.writable = Some(target.clone());
    fs::write(target.join("kept"), b"private").unwrap();
    assert_eq!(fs::read(target.join("kept")).unwrap(), b"private");
    assert_eq!(fs::read(lower.join("kept")).unwrap(), b"base");
    fs::remove_file(target.join("dir/new")).unwrap();
    assert!(lower.join("dir/new").exists());
    fixture.cleanup().unwrap();
    // Retained snapshots survive generation reset, but boot-local loop mounts
    // must not pin the durable volume across clean shutdown or recovery.
    fixture.chains = vec![parent, child.clone()];
    crate::layer_views::publish(&store, &child).unwrap();
    assert!(layer_erofs::mounts::count().unwrap() > 0);
    crate::layer_views::reset().unwrap();
    assert_eq!(layer_erofs::mounts::count(), Some(0));
    assert!(store.contains(&child, CONFIG).unwrap());
    crate::layer_views::publish(&store, &child).unwrap();
    assert_eq!(fs::read(lower.join("kept")).unwrap(), b"base");
    crate::layer_views::reset().unwrap();
    let fallback = Store::open(store.root.clone()).unwrap();
    crate::layer_views::publish(&fallback, &child).unwrap();
    assert_eq!(layer_erofs::mounts::count(), Some(0));
    assert_eq!(fs::read(lower.join("kept")).unwrap(), b"base");
    assert!(!lower.join("removed").exists());
    assert!(!lower.join("dir/old").exists());
    crate::layer_views::reset().unwrap();
}

#[test]
#[ignore = "requires explicit disposable root Linux EROFS QA engine"]
fn conversion_cancellation_and_unpublished_recovery() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_uid(0);
    header.set_gid(0);
    header.set_mode(0o644);
    header.set_size(2 * 1024 * 1024);
    archive
        .append_data(&mut header, "payload", io::repeat(47).take(2 * 1024 * 1024))
        .unwrap();
    let bytes = archive.into_inner().unwrap();
    let hash = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
    let cancelled = std::cell::Cell::new(false);
    let check = || {
        for transaction in store.root.join("staging").read_dir()? {
            if transaction?.path().join(layer_erofs::IMAGE).try_exists()? {
                cancelled.set(true);
                anyhow::bail!("cancel after EROFS construction begins");
            }
        }
        Ok(())
    };
    assert!(
        store
            .prepare_stream(
                Preparation {
                    parent: None,
                    diff_id: &hash,
                    blob: &hash,
                    media_type: TAR,
                    config: CONFIG
                },
                &mut bytes.as_slice(),
                bytes.len() as u64,
                &check
            )
            .is_err()
    );
    assert!(cancelled.get());
    assert_eq!(store.root.join("snapshots").read_dir().unwrap().count(), 0);
    assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
    assert_eq!(store.used_bytes(), 0);
    // Recovery removes a never-published partial artifact, but cannot invent a
    // receipt or treat a committed partial artifact as a raw snapshot.
    let incomplete = store.root.join("staging/.tmp-erofs-interrupted");
    fs::create_dir(&incomplete).unwrap();
    fs::write(incomplete.join(layer_erofs::IMAGE), [0; 4096]).unwrap();
    drop(store);
    let reopened = Store::open(fixture.dir.path().join("store")).unwrap();
    assert!(!incomplete.exists());
    assert_eq!(reopened.used_bytes(), 0);
    assert!(!reopened.contains(&hash, CONFIG).unwrap());
}

#[test]
#[ignore = "private helper for killed EROFS publication case"]
fn publication_child() {
    let root = PathBuf::from(std::env::var_os("CONJET_EROFS_CHILD_ROOT").unwrap());
    assert_eq!(root.parent(), Some(Path::new("/qa/erofs")));
    let stage = std::env::var("CONJET_EROFS_CHILD_STAGE").unwrap();
    assert!(matches!(stage.as_str(), "sealed" | "synced" | "published"));
    let mut store = Store::open(root.join("store")).unwrap();
    store.enable_erofs(Tools {
        mkfs: "/etc/conjet/mkfs.erofs".into(),
        fsck: "/etc/conjet/fsck.erofs".into(),
    });
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_size(7);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mode(0o644);
    archive
        .append_data(&mut header, "proof", &b"durable"[..])
        .unwrap();
    let bytes = archive.into_inner().unwrap();
    let hash = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
    fs::write(root.join("chain"), &hash).unwrap();
    let ready = || -> anyhow::Result<()> {
        fs::write(root.join("ready"), &stage)?;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    store
        .prepare_stream(
            Preparation {
                parent: None,
                diff_id: &hash,
                blob: &hash,
                media_type: TAR,
                config: CONFIG,
            },
            &mut bytes.as_slice(),
            bytes.len() as u64,
            &|| {
                let sealed = store.root.join("staging").read_dir()?.any(|entry| {
                    entry.is_ok_and(|entry| entry.path().join(layer_erofs::RECEIPT).exists())
                });
                let blob = store.blob(&hash)?.exists();
                if sealed && ((stage == "sealed" && !blob) || (stage == "synced" && blob)) {
                    ready()?;
                }
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(stage, "published");
    ready().unwrap();
}

#[test]
#[ignore = "requires explicit disposable root Linux EROFS QA engine"]
fn killed_publication_recovers_and_retries() {
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    struct Owned(Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            self.0.wait().expect("reap publication child");
        }
    }
    let started = Instant::now();
    for stage in ["sealed", "synced", "published"] {
        let fixture = Fixture::new();
        let mut child = Owned(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "layer_store::erofs_tests::publication_child",
                    "--ignored",
                ])
                .env("CONJET_EROFS_CHILD_ROOT", fixture.dir.path())
                .env("CONJET_EROFS_CHILD_STAGE", stage)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        while !fixture.dir.path().join("ready").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "publication child readiness deadline"
            );
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "publication child exited early"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(child); // actual SIGKILL and reap, not a simulated error return
        let store = fixture.store();
        let chain = fs::read_to_string(fixture.dir.path().join("chain")).unwrap();
        assert_eq!(
            store.contains(&chain, CONFIG).unwrap(),
            stage == "published"
        );
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        if stage == "published" {
            let mount = layer_erofs::mounts::attach(&store.snapshot(&chain).unwrap(), &chain)
                .unwrap()
                .unwrap();
            assert_eq!(fs::read(mount.join("proof")).unwrap(), b"durable");
            layer_erofs::mounts::remove(&chain).unwrap();
        } else {
            // Retry the same deterministic transaction after recovery.
            let mut child = Owned(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "layer_store::erofs_tests::publication_child",
                        "--ignored",
                    ])
                    .env("CONJET_EROFS_CHILD_ROOT", fixture.dir.path())
                    .env("CONJET_EROFS_CHILD_STAGE", "published")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            while fs::read_to_string(fixture.dir.path().join("ready")).unwrap() != "published" {
                assert!(started.elapsed() < Duration::from_secs(10));
                assert!(child.0.try_wait().unwrap().is_none());
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(child);
            assert!(fixture.store().contains(&chain, CONFIG).unwrap());
        }
    }
}
