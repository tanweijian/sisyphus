//! Upgrade package metadata and body coordination over generic object storage.

use super::AgentVersion;
pub use super::upgrade_package_models::{
    PACKAGE_NAME_MAX, TargetArch, TargetOs, UpgradePackageMeta, validate_package_name,
};
use sisyphus_storage::database::{StoreError, now_ms};
use sisyphus_storage::object_store::{LocalObjectStore, ObjectError, ObjectStore, ObjectStream};
use sqlx::SqlitePool;

/// Parsed upload details. Body measurements are supplied by the object adapter.
pub struct NewUpgradePackage {
    /// Globally unique package name, also the historical object key.
    pub package_name: String,
    /// Version parsed and authorized by Server.
    pub version: AgentVersion,
    /// Target operating system.
    pub target_os: TargetOs,
    /// Target architecture.
    pub target_arch: TargetArch,
}

#[derive(Debug, Clone)]
enum PackageMetadata {
    Sqlite(UpgradePackageRepo),
    Postgres(super::postgres::AgentRepo),
}

/// Business workflow joining package metadata and generic object bodies.
///
/// The supplied adapter is rooted at the existing upgrade package namespace:
/// keys remain package names, so historical local files need no migration.
/// Upload publishes metadata after the body succeeds. Deletion retains the
/// existing metadata-first, best-effort body cleanup semantics. These are
/// separate backend operations, not a distributed transaction.
#[derive(Debug, Clone)]
pub struct UpgradePackageStore<S = LocalObjectStore> {
    metadata: PackageMetadata,
    objects: S,
}

impl<S: ObjectStore> UpgradePackageStore<S> {
    /// Assemble SQLite metadata and an independently configured object adapter.
    pub fn sqlite(metadata: UpgradePackageRepo, objects: S) -> Self {
        Self {
            metadata: PackageMetadata::Sqlite(metadata),
            objects,
        }
    }

    /// Assemble PostgreSQL metadata and an independently configured object adapter.
    pub fn postgres(metadata: super::postgres::AgentRepo, objects: S) -> Self {
        Self {
            metadata: PackageMetadata::Postgres(metadata),
            objects,
        }
    }

    /// Stream and measure a package body, then publish or replace its metadata.
    pub async fn upload(
        &self,
        package: NewUpgradePackage,
        body: ObjectStream,
    ) -> Result<UpgradePackageMeta, StoreError> {
        validate_package_name(&package.package_name)?;
        let written = self
            .objects
            .put(&package.package_name, body)
            .await
            .map_err(object_error)?;
        let meta = UpgradePackageMeta {
            package_name: package.package_name,
            version: package.version,
            target_os: package.target_os,
            target_arch: package.target_arch,
            size: written.size,
            sha256: written.sha256,
            created_at: now_ms(),
        };
        match &self.metadata {
            PackageMetadata::Sqlite(repo) => repo.record(&meta).await?,
            PackageMetadata::Postgres(repo) => repo.record_upgrade_package(&meta).await?,
        }
        Ok(meta)
    }

    /// Read metadata for management and upgrade command matching.
    pub async fn find(&self, name: &str) -> Result<Option<UpgradePackageMeta>, StoreError> {
        match &self.metadata {
            PackageMetadata::Sqlite(repo) => repo.find(name).await,
            PackageMetadata::Postgres(repo) => repo.upgrade_package(name).await,
        }
    }

    /// List uploaded packages in stable name order.
    pub async fn list(&self) -> Result<Vec<UpgradePackageMeta>, StoreError> {
        match &self.metadata {
            PackageMetadata::Sqlite(repo) => repo.list().await,
            PackageMetadata::Postgres(repo) => repo.upgrade_packages().await,
        }
    }

    /// Open a body with its download metadata. Missing metadata is NotFound;
    /// a missing body for recorded metadata remains an IO/backend failure.
    pub async fn open(&self, name: &str) -> Result<(UpgradePackageMeta, ObjectStream), StoreError> {
        let meta = self
            .find(name)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("升级包 {name} 不存在")))?;
        validate_package_name(name)?;
        let body = self.objects.get(name).await.map_err(object_error)?;
        Ok((meta, body))
    }

    /// Remove metadata and attempt idempotent body cleanup; false means absent.
    pub async fn delete(&self, name: &str) -> Result<bool, StoreError> {
        let deleted = match &self.metadata {
            PackageMetadata::Sqlite(repo) => repo.delete(name).await?,
            PackageMetadata::Postgres(repo) => repo.delete_upgrade_package(name).await?,
        };
        if deleted {
            let _ = self.objects.delete(name).await;
        }
        Ok(deleted)
    }
}

fn object_error(error: ObjectError) -> StoreError {
    match error {
        ObjectError::InvalidKey(message) => StoreError::Invalid(message),
        ObjectError::Io(error) => StoreError::Io(error),
        ObjectError::NotFound(message) => {
            StoreError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, message))
        }
        ObjectError::Access(message) => StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            message,
        )),
        ObjectError::MissingBucket(message) | ObjectError::Backend(message) => {
            StoreError::Io(std::io::Error::other(message))
        }
    }
}

/// SQLite upgrade package metadata repository.
#[derive(Debug, Clone)]
pub struct UpgradePackageRepo {
    pool: SqlitePool,
}

impl UpgradePackageRepo {
    /// Assemble from the transitional SQLite bundle without exposing a driver pool to Server.
    pub fn from_bundle(bundle: &crate::bundle::StoreBundle) -> Self {
        Self::new(bundle.sqlite_pool_compat().clone())
    }

    /// 从既有池装配（表已由迁移建好）。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 记录一行包元数据（上传完成时）。`package_name` 唯一——同名再传覆盖为
    /// 最新（`ON CONFLICT DO UPDATE`，与字节层 rename 覆盖同语义）。`version`
    /// 以 JSON 文本列存储（与 `agents.agent_version` 同形态）。
    pub async fn record(&self, meta: &UpgradePackageMeta) -> Result<(), StoreError> {
        let version_json =
            serde_json::to_string(&meta.version).map_err(StoreError::DefinitionJson)?;
        sqlx::query(
            "INSERT INTO upgrade_packages
                (package_name, version, target_os, target_arch, size, sha256, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (package_name) DO UPDATE SET
               version = excluded.version, target_os = excluded.target_os,
               target_arch = excluded.target_arch, size = excluded.size,
               sha256 = excluded.sha256, created_at = excluded.created_at",
        )
        .bind(&meta.package_name)
        .bind(version_json)
        .bind(meta.target_os.as_str())
        .bind(meta.target_arch.as_str())
        .bind(meta.size as i64)
        .bind(&meta.sha256)
        .bind(meta.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 按包名查询（下载端点取 size/sha256 做响应头）。不存在返回 `None`。
    pub async fn find(&self, package_name: &str) -> Result<Option<UpgradePackageMeta>, StoreError> {
        let row = sqlx::query_as::<_, (String, String, String, String, i64, String, i64)>(
            "SELECT package_name, version, target_os, target_arch, size, sha256, created_at
             FROM upgrade_packages WHERE package_name = ?",
        )
        .bind(package_name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(map_meta).transpose()
    }

    /// 全部包（管理面清单；按包名排序输出稳定）。
    pub async fn list(&self) -> Result<Vec<UpgradePackageMeta>, StoreError> {
        let rows = sqlx::query_as::<_, (String, String, String, String, i64, String, i64)>(
            "SELECT package_name, version, target_os, target_arch, size, sha256, created_at
             FROM upgrade_packages ORDER BY package_name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(map_meta).collect()
    }

    /// 删除包元数据行；正文删除由 [`UpgradePackageStore`] 协调。
    /// 返回 false 表示包不存在。
    pub async fn delete(&self, package_name: &str) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM upgrade_packages WHERE package_name = ?")
            .bind(package_name)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

/// 元组行 → [`UpgradePackageMeta`]（`version` JSON 列解析、target_os/arch 落库
/// 文本解析；脏数据视为库损坏）。
fn map_meta(
    (package_name, version_json, target_os, target_arch, size, sha256, created_at): (
        String,
        String,
        String,
        String,
        i64,
        String,
        i64,
    ),
) -> Result<UpgradePackageMeta, StoreError> {
    let version: AgentVersion =
        serde_json::from_str(&version_json).map_err(StoreError::DefinitionJson)?;
    Ok(UpgradePackageMeta {
        package_name,
        version,
        target_os: TargetOs::parse(&target_os)?,
        target_arch: TargetArch::parse(&target_arch)?,
        size: size as u64,
        sha256,
        created_at,
    })
}
