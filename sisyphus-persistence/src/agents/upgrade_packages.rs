//! SQLite upgrade package metadata. Package bytes retain their existing local store.

pub use sisyphus_storage::agents::upgrade_packages::{
    LocalDiskUpgradePackageStore, PACKAGE_NAME_MAX, TargetArch, TargetOs, UpgradePackageBytes,
    UpgradePackageMeta, validate_package_name,
};
use sisyphus_storage::{agents::registry::AgentVersion, database::StoreError};
use sqlx::SqlitePool;
/// SQLite upgrade package metadata repository.
#[derive(Debug, Clone)]
pub struct UpgradePackageRepo {
    pool: SqlitePool,
}

impl UpgradePackageRepo {
    /// Assemble from the transitional SQLite bundle without exposing a driver pool to Server.
    pub fn from_bundle(bundle: &sisyphus_storage::bundle::StoreBundle) -> Self {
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

    /// 删除包元数据行（字节文件由 [`LocalDiskUpgradePackageStore::delete`] 另删）。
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

#[cfg(test)]
#[path = "upgrade_packages_tests.rs"]
mod behavior_tests;
