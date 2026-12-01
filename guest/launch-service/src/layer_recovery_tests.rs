//! Explicitly invoked Linux checks on an owned, disposable fixture volume.
//! Never selected by the ordinary test suite; no production fault switch.
use super::*;
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const CONFIG: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TAR: &str = "application/vnd.oci.image.layer.v1.tar";

fn qa() -> PathBuf {
    let path =
        PathBuf::from(std::env::var_os("CONJET_LAYER_RECOVERY_QA").expect("explicit QA root"));
    assert_eq!(path, Path::new("/qa/layer-recovery"));
    fs::create_dir_all(&path).unwrap();
    assert_eq!(path.symlink_metadata().unwrap().uid(), unsafe {
        libc::geteuid()
    });
    assert!(path.symlink_metadata().unwrap().is_dir());
    path
}

// Production maps image IDs into guest-host IDs. This executable runs inside
// that already-mapped container namespace, where image UID/GID zero is visible
// as zero. Keep the real lchown/permissions calls; select identity mapping only
// on these test Store instances, never through a product environment switch.
fn open(root: PathBuf) -> Store {
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let mut store = Store::open(root).unwrap();
    store.test_owner_base = Some((0, 0));
    store
}

fn payload() -> (Vec<u8>, String) {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_size(2 * 1024 * 1024);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mode(0o644);
    tar.append_data(&mut header, "proof", io::repeat(71).take(2 * 1024 * 1024))
        .unwrap();
    let bytes = tar.into_inner().unwrap();
    let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
    (bytes, digest)
}

fn prepare(store: &Store, check: &impl Fn() -> anyhow::Result<()>) -> anyhow::Result<String> {
    let (bytes, digest) = payload();
    store.prepare_stream(
        Preparation {
            parent: None,
            diff_id: &digest,
            blob: &digest,
            media_type: TAR,
            config: CONFIG,
        },
        &mut &bytes[..],
        bytes.len() as u64,
        check,
    )
}

fn verify(store: &Store) {
    let (_, digest) = payload();
    assert!(store.contains(&digest, CONFIG).unwrap());
    assert_eq!(
        fs::metadata(
            store
                .root
                .join("snapshots")
                .join(suffix(&digest).unwrap())
                .join("root/proof")
        )
        .unwrap()
        .len(),
        2 * 1024 * 1024
    );
    assert!(
        fs::read(store.snapshot(&digest).unwrap().join("root/proof"))
            .unwrap()
            .iter()
            .all(|byte| *byte == 71)
    );
    let blob = fs::read(store.blob(&digest).unwrap()).unwrap();
    assert_eq!(format!("sha256:{}", hex(&Sha256::digest(blob))), digest);
    assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
}

#[test]
#[ignore = "requires an explicitly owned disposable Linux fixture filesystem"]
fn real_enospc_rolls_back_and_recovers() {
    let started = Instant::now();
    let root = qa().join("enospc");
    let store = open(root);
    let filler = tempfile::NamedTempFile::new_in(qa()).unwrap();
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    assert_eq!(
        unsafe { libc::fstatvfs(filler.as_file().as_raw_fd(), stats.as_mut_ptr()) },
        0
    );
    let stats = unsafe { stats.assume_init() };
    let available = stats.f_bavail.checked_mul(stats.f_frsize).unwrap();
    assert!(available > 8 * 1024 * 1024 && available < 32 * 1024 * 1024 * 1024);
    // Reserve filesystem extents, not RAM or a giant host-side byte buffer.
    let code = unsafe {
        libc::posix_fallocate(
            filler.as_file().as_raw_fd(),
            0,
            (available - 64 * 1024) as i64,
        )
    };
    assert_eq!(
        code,
        0,
        "owned filler allocation: {}",
        io::Error::from_raw_os_error(code)
    );
    let failure = prepare(&store, &|| {
        ensure!(started.elapsed() < Duration::from_secs(10), "QA deadline");
        Ok(())
    })
    .unwrap_err();
    // Free the owned filler before assertions/recovery, including panic unwind.
    drop(filler);
    assert!(
        failure.chain().any(|cause| cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.raw_os_error() == Some(libc::ENOSPC))),
        "expected real ENOSPC, got {failure:#}"
    );
    let (_, digest) = payload();
    assert!(!store.contains(&digest, CONFIG).unwrap());
    assert!(!store.blob(&digest).unwrap().exists());
    assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
    prepare(&store, &|| Ok(())).unwrap();
    verify(&store);
    assert!(started.elapsed() < Duration::from_secs(13));
}

struct Reaped(Child);
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().expect("reap owned child");
    }
}

#[test]
#[ignore = "helper only, spawned by the bounded interruption check"]
fn transaction_child() {
    let stage = std::env::var("CONJET_LAYER_RECOVERY_STAGE").unwrap();
    assert!(stage == "before-blob" || stage == "after-sync");
    let root = qa().join(&stage);
    let store = open(root.join("store"));
    let (_, digest) = payload();
    prepare(&store, &|| {
        let receipt = store
            .root
            .join("staging")
            .read_dir()?
            .any(|item| item.is_ok_and(|item| item.path().join("receipt.json").exists()));
        let blob = store.blob(&digest)?.exists();
        if receipt && blob == (stage == "after-sync") {
            fs::write(root.join("ready"), stage.as_bytes())?;
            loop {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    })
    .unwrap();
    panic!("transaction never reached the selected boundary");
}

#[test]
#[ignore = "requires an explicitly owned disposable Linux fixture volume"]
fn killed_transactions_recover_without_partial_snapshots() {
    let started = Instant::now();
    for stage in ["before-blob", "after-sync"] {
        let root = qa().join(stage);
        fs::create_dir(&root).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "layer_store::recovery_tests::transaction_child",
                "--nocapture",
            ])
            .env("CONJET_LAYER_RECOVERY_STAGE", stage)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut child = Reaped(child);
        while !root.join("ready").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "boundary deadline"
            );
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "child exited before boundary"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(child); // SIGKILL + wait; the transaction destructor cannot run.
        let store = open(root.join("store"));
        let (_, digest) = payload();
        assert!(!store.contains(&digest, CONFIG).unwrap());
        assert_eq!(store.blob(&digest).unwrap().exists(), stage == "after-sync");
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        prepare(&store, &|| Ok(())).unwrap();
        verify(&store);
    }
    assert!(started.elapsed() < Duration::from_secs(13));
}

#[test]
#[ignore = "requires the retained owned volume after VM restart"]
fn published_content_survives_vm_restart() {
    for path in ["enospc", "before-blob/store", "after-sync/store"] {
        verify(&open(qa().join(path)));
    }
    assert_eq!(
        fs::read(qa().join("pressure-canary")).unwrap(),
        vec![93; 65_536]
    );
}

fn counter(file: &str, key: &str) -> u64 {
    fs::read_to_string(Path::new("/sys/fs/cgroup").join(file))
        .unwrap()
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(' ')?;
            (name == key).then(|| value.parse().unwrap())
        })
        .unwrap()
}

#[test]
#[ignore = "requires an owned container with a 256 MiB memory limit"]
fn active_canary_survives_measured_cgroup_reclaim() {
    let started = Instant::now();
    assert_eq!(
        fs::read_to_string("/sys/fs/cgroup/memory.max")
            .unwrap()
            .trim(),
        "268435456"
    );
    let scans = counter("memory.stat", "pgscan");
    let oom = counter("memory.events", "oom_kill");
    let canary = vec![93; 65_536];
    fs::write(qa().join("pressure-canary"), &canary).unwrap();
    File::open(qa().join("pressure-canary"))
        .unwrap()
        .sync_all()
        .unwrap();
    let mut cache = tempfile::tempfile_in(qa()).unwrap();
    let block = [71; 65_536];
    for _ in 0..2048 {
        cache.write_all(&block).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
    }
    cache.sync_all().unwrap();
    // Keep anonymous data live while reading 128 MiB of cache through a 256 MiB
    // cgroup. Kernel reclaim must actually occur; allocation alone is not proof.
    let anonymous = vec![39_u8; 192 * 1024 * 1024];
    use std::io::{Seek, SeekFrom};
    cache.seek(SeekFrom::Start(0)).unwrap();
    let mut observed = [0; 65_536];
    for _ in 0..2048 {
        cache.read_exact(&mut observed).unwrap();
        assert_eq!(observed, block);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
    assert_eq!(fs::read(qa().join("pressure-canary")).unwrap(), canary);
    assert!(anonymous.iter().all(|value| *value == 39));
    let after = counter("memory.stat", "pgscan");
    assert!(after > scans, "no observed cgroup reclaim");
    assert_eq!(counter("memory.events", "oom_kill"), oom);
    println!(
        "reclaim_pgscan_delta={} canary_verified=true",
        after - scans
    );
    drop(anonymous);
    drop(cache);
    for path in ["enospc", "before-blob/store", "after-sync/store"] {
        verify(&open(qa().join(path)));
    }
    assert!(started.elapsed() < Duration::from_secs(13));
}
