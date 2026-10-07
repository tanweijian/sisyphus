//! Regression coverage for temporary SQLite directories on Windows.

mod common;

#[cfg(windows)]
use common::test_tempdir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_app_drop_removes_database_directory() {
    let mut leftovers = 0;
    for _ in 0..30 {
        let app = common::test_app().await;
        let path = app.web.parent().unwrap().to_path_buf();
        drop(app);
        if path.exists() {
            leftovers += 1;
            // Keep a failing regression run from leaving its own test databases behind.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            std::fs::remove_dir_all(path).expect("clean regression database");
        }
    }
    assert_eq!(leftovers, 0, "TestApp left temporary SQLite directories");
}

#[cfg(windows)]
#[test]
fn directory_drop_waits_for_file_handle_to_close() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = test_tempdir::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path.join("locked.db"))
        .unwrap();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(file);
    });
    drop(dir);
    let removed_at_drop = !path.exists();
    worker.join().unwrap();
    if !removed_at_drop {
        std::fs::remove_dir_all(path).expect("clean locked-file regression directory");
    }
    assert!(
        removed_at_drop,
        "directory remained after its owner was dropped"
    );
}
