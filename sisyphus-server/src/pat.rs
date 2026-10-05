//! 个人访问令牌应用能力。
//!
//! 这是 PAT 垂直切片的第一个应用 seam：两种数据库后端只在适配器处有
//! 差异，创建、列表、吊销的规则、令牌生命周期和审计副作用统一在这里。

use sisyphus_store::{
    database::StoreError,
    security::{
        audit::{AuditEvent, AuditRepo},
        postgres_identity::PostgresIdentity,
        tokens::{PatRepo, PatRow},
    },
};

use crate::auth::{TokenFamily, generate_token, token_hash};

const TOKEN_ATTEMPTS: usize = 3;

/// PAT 创建输入。时间由 HTTP 适配器传入，便于契约测试使用确定的时钟。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CreateInput {
    /// 管理用名称。
    pub name: String,
    /// Unix 毫秒；`None` 表示永不过期。
    pub expires_at: Option<i64>,
    /// 创建时间（Unix 毫秒）。
    pub now: i64,
}

/// 应用层校验问题，不携带 HTTP 或数据库类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationIssue {
    /// 输入字段路径。
    pub path: String,
    /// 人读错误信息。
    pub message: String,
}

/// PAT 应用错误。
#[derive(Debug)]
pub(crate) enum Error {
    /// 输入校验失败。
    Validation(Vec<ValidationIssue>),
    /// 当前用户不拥有目标令牌。
    NotFound,
    /// 持久化失败；具体驱动错误只在应用 seam 内记录，不向调用方泄漏。
    Storage,
    /// 随机令牌连续碰撞唯一约束。
    TokenGeneration,
}

impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        tracing::error!(error = %error, "PAT 应用持久化失败");
        Self::Storage
    }
}

/// 创建结果；明文令牌只存在于这个结果中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Created {
    /// 完整明文令牌（仅创建响应返回）。
    pub token: String,
    /// 数据库行 id。
    pub id: i64,
    /// 令牌名称。
    pub name: String,
    /// 过期时间。
    pub expires_at: Option<i64>,
    /// 创建时间。
    pub created_at: i64,
}

/// PAT 列表项；不把持久化行或 token hash 暴露给 HTTP adapter。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    /// 数据库行 id。
    pub id: i64,
    /// 令牌名称。
    pub name: String,
    /// 过期时间。
    pub expires_at: Option<i64>,
    /// 创建时间。
    pub created_at: i64,
}

/// 后端中立的 PAT 应用能力。
#[derive(Debug, Clone)]
pub(crate) enum Application {
    /// SQLite 仓储适配器。
    Sqlite { pats: PatRepo, audit: AuditRepo },
    /// PostgreSQL 仓储适配器。
    Postgres {
        persistence: std::sync::Arc<tokio::sync::RwLock<Option<sisyphus_store::PostgresStore>>>,
    },
}

impl Application {
    /// 装配 SQLite PAT 能力。
    pub(crate) fn sqlite(pats: PatRepo, audit: AuditRepo) -> Self {
        Self::Sqlite { pats, audit }
    }

    /// 装配 PostgreSQL PAT 能力。
    pub(crate) fn postgres(
        persistence: std::sync::Arc<tokio::sync::RwLock<Option<sisyphus_store::PostgresStore>>>,
    ) -> Self {
        Self::Postgres { persistence }
    }

    async fn postgres_identity(&self) -> Result<PostgresIdentity, StoreError> {
        let Self::Postgres { persistence } = self else {
            unreachable!("postgres PAT adapter requested from sqlite")
        };
        Ok(persistence
            .read()
            .await
            .as_ref()
            .ok_or_else(|| StoreError::Conflict("持久化尚未就绪".into()))?
            .identity())
    }

    /// 创建 PAT，并写入统一的审计事件。
    pub(crate) async fn create(
        &self,
        user_id: i64,
        actor: &str,
        input: CreateInput,
    ) -> Result<Created, Error> {
        let name = input.name.trim();
        let mut issues = Vec::new();
        if name.is_empty() {
            issues.push(ValidationIssue {
                path: "name".into(),
                message: "令牌名不能为空".into(),
            });
        }
        if input
            .expires_at
            .is_some_and(|expires_at| expires_at <= input.now)
        {
            issues.push(ValidationIssue {
                path: "expires_at".into(),
                message: "过期时间必须晚于当前时间".into(),
            });
        }
        if !issues.is_empty() {
            return Err(Error::Validation(issues));
        }

        for _ in 0..TOKEN_ATTEMPTS {
            let token = generate_token(TokenFamily::Pat);
            let row = match self
                .insert(
                    user_id,
                    name,
                    &token_hash(&token),
                    input.expires_at,
                    input.now,
                )
                .await
            {
                Ok(row) => row,
                Err(StoreError::Unique(_)) => continue,
                Err(error) => return Err(error.into()),
            };
            self.audit_created(input.now, actor, &row.name).await?;
            return Ok(Created {
                token,
                id: row.id,
                name: row.name,
                expires_at: row.expires_at,
                created_at: row.created_at,
            });
        }
        Err(Error::TokenGeneration)
    }

    /// 列出当前用户 PAT（不含令牌值）。
    pub(crate) async fn list(&self, user_id: i64) -> Result<Vec<Listed>, Error> {
        let rows = match self {
            Self::Sqlite { pats, .. } => pats.list_by_user(user_id).await?,
            Self::Postgres { .. } => self.postgres_identity().await?.list_pats(user_id).await?,
        };
        Ok(rows.into_iter().map(listed).collect())
    }

    /// 吊销当前用户 PAT，并记录审计。
    pub(crate) async fn revoke(
        &self,
        user_id: i64,
        actor: &str,
        id: i64,
        now: i64,
    ) -> Result<(), Error> {
        let row = match self {
            Self::Sqlite { pats, .. } => {
                let row = pats.get_by_user(user_id, id).await?;
                if row.is_some() {
                    pats.delete(user_id, id).await?;
                }
                row
            }
            Self::Postgres { .. } => {
                self.postgres_identity()
                    .await?
                    .revoke_pat(user_id, id)
                    .await?
            }
        };
        let row = row.ok_or(Error::NotFound)?;
        self.audit_revoked(now, actor, &row.name).await?;
        Ok(())
    }

    async fn insert(
        &self,
        user_id: i64,
        name: &str,
        hash: &str,
        expires_at: Option<i64>,
        now: i64,
    ) -> Result<PatRow, StoreError> {
        match self {
            Self::Sqlite { pats, .. } => pats.insert(user_id, name, hash, expires_at, now).await,
            Self::Postgres { .. } => {
                self.postgres_identity()
                    .await?
                    .insert_pat(user_id, name, hash, expires_at, now)
                    .await
            }
        }
    }

    async fn audit_created(&self, now: i64, actor: &str, name: &str) -> Result<(), Error> {
        let detail = serde_json::json!({ "name": name }).to_string();
        match self {
            Self::Sqlite { audit, .. } => {
                audit
                    .insert(now, actor, AuditEvent::PatCreated, None, Some(&detail))
                    .await?;
            }
            Self::Postgres { .. } => {
                self.postgres_identity()
                    .await?
                    .audit(now, actor, "pat_created", None, Some(&detail))
                    .await?;
            }
        }
        Ok(())
    }

    async fn audit_revoked(&self, now: i64, actor: &str, name: &str) -> Result<(), Error> {
        let detail = serde_json::json!({ "name": name }).to_string();
        match self {
            Self::Sqlite { audit, .. } => {
                audit
                    .insert(now, actor, AuditEvent::PatRevoked, None, Some(&detail))
                    .await?;
            }
            Self::Postgres { .. } => {
                self.postgres_identity()
                    .await?
                    .audit(now, actor, "pat_revoked", None, Some(&detail))
                    .await?;
            }
        }
        Ok(())
    }
}

fn listed(row: PatRow) -> Listed {
    Listed {
        id: row.id,
        name: row.name,
        expires_at: row.expires_at,
        created_at: row.created_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn application_contract_covers_validation_lifecycle_and_audit() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let persistence = sisyphus_store::SqliteStore::open(dir.path())
            .await
            .expect("migration");
        let user = persistence
            .users()
            .create("pat-owner", "opaque-hash", false)
            .await
            .expect("user");
        let app = Application::sqlite(persistence.pats(), persistence.audit());

        let invalid = app
            .create(
                user.id,
                "pat-owner",
                CreateInput {
                    name: "   ".into(),
                    expires_at: Some(10),
                    now: 10,
                },
            )
            .await
            .expect_err("invalid PAT");
        assert!(matches!(invalid, Error::Validation(issues) if issues.len() == 2));

        let created = app
            .create(
                user.id,
                "pat-owner",
                CreateInput {
                    name: "ci".into(),
                    expires_at: None,
                    now: 11,
                },
            )
            .await
            .expect("create PAT");
        assert!(created.token.starts_with("sis_"));
        assert_eq!(app.list(user.id).await.expect("list").len(), 1);

        app.revoke(user.id, "pat-owner", created.id, 12)
            .await
            .expect("revoke PAT");
        assert!(
            app.list(user.id)
                .await
                .expect("list after revoke")
                .is_empty()
        );
        let events = persistence
            .audit()
            .query(
                &sisyphus_store::security::audit::AuditQuery {
                    event: None,
                    user: None,
                    project: None,
                    since: None,
                    until: None,
                },
                10,
                0,
            )
            .await
            .expect("audit");
        assert_eq!(
            events
                .iter()
                .map(|event| event.event.as_str())
                .collect::<Vec<_>>(),
            ["pat_revoked", "pat_created"]
        );
    }
}
