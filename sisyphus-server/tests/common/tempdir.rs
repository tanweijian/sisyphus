//! Temporary directories that wait for SQLite worker handles to close on Windows.
#![allow(dead_code)] // Each test binary uses a different subset of the helpers.

use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

/// A test directory, dropped after the resources that use its files.
#[derive(Debug)]
pub struct TempDir(tempfile::TempDir);

impl TempDir {
    /// Borrow the directory path without transferring its cleanup ownership.
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

/// Create a directory inside the repository's test scratch directory.
pub fn tempdir() -> io::Result<TempDir> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
    std::fs::create_dir_all(&root)?;
    tempdir_in(root)
}

/// Create a directory under a caller-selected test root.
pub fn tempdir_in(root: impl AsRef<Path>) -> io::Result<TempDir> {
    tempfile::tempdir_in(root).map(TempDir)
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Pool drop signals SQLite's independent worker threads; it does not join them.
        // Retry only Windows sharing/access errors, and bound the wait so an actual
        // ownership bug cannot leave a test stuck or silently leak a directory.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match std::fs::remove_dir_all(self.path()) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(error)
                    if cfg!(windows)
                        && matches!(error.raw_os_error(), Some(5 | 32 | 33))
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => {
                    let message = format!(
                        "清理测试临时目录 {} 失败：{error}；请先释放连接、文件和后台任务",
                        self.path().display()
                    );
                    if std::thread::panicking() {
                        // Preserve the original assertion failure rather than double-panic.
                        eprintln!("{message}");
                    } else {
                        panic!("{message}");
                    }
                    return;
                }
            }
        }
    }
}
