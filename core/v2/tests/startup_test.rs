use std::fs::OpenOptions;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

const EF1_UMASK: u32 = 0o027;

unsafe extern "C" {
    fn umask(mask: u32) -> u32;
}

struct UmaskGuard(u32);

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        unsafe {
            umask(self.0);
        }
    }
}

fn pin_restrictive_umask() -> UmaskGuard {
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
