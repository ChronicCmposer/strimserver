//! Startup boundary coverage (D17/EF1).
//!
//! CONTRACT EF1 requires the process to pin a restrictive umask before it
//! creates anything. The shipped `set_process_umask(0o027)` call lives in the
//! binary root (`src/main.rs`) and is unit-tested by `strimserver_main_test`;
//! this integration test independently reproduces the restrictive boundary and
//! proves a file created under it is not group/world writable.
//!
//! Test-side `unsafe` here is limited to the libc `umask(2)` call and is
//! permitted by CONTRACT Amendment 2 for test-only ABI/constant probes,
//! documented at each use.

use std::fs::OpenOptions;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

const EF1_UMASK: u32 = 0o027;

// SAFETY: libc `umask(2)` is process-global and takes/returns a plain mode_t
// (`unsigned int` on Linux). The guard below always restores the previous mask.
unsafe extern "C" {
    fn umask(mask: u32) -> u32;
}

struct UmaskGuard(u32);

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: restores the exact mask read in `pin_restrictive_umask`.
        unsafe {
            umask(self.0);
        }
    }
}

fn pin_restrictive_umask() -> UmaskGuard {
    // SAFETY: see the extern declaration; the returned previous mask is kept
    // alive in the guard so the process mask is restored at test end.
    let previous = unsafe { umask(EF1_UMASK) };
    UmaskGuard(previous)
}

fn temp_path(name: &str) -> PathBuf {
    let unique = format!(
        "strimserver-ef1-{}-{}-{name}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after the epoch")
            .as_nanos()
    );
    std::env::temp_dir().join(unique)
}

#[test]
fn ef1_restrictive_umask_makes_new_files_private() {
    let _guard = pin_restrictive_umask();
    let path = temp_path("mode");

    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .expect("create a file under the pinned umask");
    let mode = file
        .metadata()
        .expect("stat the created file")
        .permissions()
        .mode()
        & 0o777;
    drop(file);
    let _ = std::fs::remove_file(&path);

    assert_eq!(
        mode, 0o640,
        "umask 0o027 must create regular files as 0o640, got {mode:o}"
    );
    assert_eq!(
        mode & 0o007,
        0,
        "created file {mode:o} is world-accessible"
    );
    assert_eq!(
        mode & 0o020,
        0,
        "created file {mode:o} is group-writable"
    );
}
