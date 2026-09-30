//! Serialize object publication and deletion within one Server.
pub async fn lock_object_scope(scope: i64) -> tokio::sync::OwnedMutexGuard<()> {
    type Locks = std::collections::HashMap<i64, std::sync::Weak<tokio::sync::Mutex<()>>>;
    static LOCKS: std::sync::LazyLock<std::sync::Mutex<Locks>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(Locks::new()));
    let lock = {
        let mut locks = LOCKS.lock().unwrap_or_else(|poison| poison.into_inner());
        locks.retain(|_, value| value.strong_count() > 0);
        match locks.get(&scope).and_then(std::sync::Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(scope, std::sync::Arc::downgrade(&lock));
                lock
            }
        }
    };
    lock.lock_owned().await
}
