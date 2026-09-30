//! Log archive registration, publication and loss use cases.
use super::artifacts::Issue;
use super::*;
use crate::config::LogArchiveBackend;
use futures::StreamExt;
use tokio::io::AsyncWriteExt;

pub(crate) struct ArchiveGrant {
    pub backend: &'static str,
    pub state: &'static str,
    pub url: Option<String>,
}

fn archive_store_error(error: sisyphus_store::database::StoreError) -> Error {
    match error {
        sisyphus_store::database::StoreError::Conflict(message) => Error::conflict(message),
        sisyphus_store::database::StoreError::NotFound(message) => {
            Error::resource_not_found(message)
        }
        sisyphus_store::database::StoreError::Invalid(message) => Error::validation(
            "日志归档参数非法",
            vec![Issue {
                path: "archive".into(),
                message,
            }],
        ),
        other => Error::internal("登记日志归档", &other),
    }
}

impl Application {
    pub(crate) async fn grant_log_archive(
        &self,
        agent: i64,
        job_id: i64,
        attempt: i32,
        index: &ArchiveIndex,
    ) -> Result<ArchiveGrant, Error> {
        let job = self
            .agent_job(agent, job_id)
            .await?
            .filter(|job| job.attempt == attempt)
            .ok_or_else(|| Error::resource_not_found(format!("任务 {job_id} 不存在")))?;
        if self
            .archive_status(job_id, attempt)
            .await?
            .is_some_and(|archive| archive.state == "lost")
        {
            return Ok(ArchiveGrant {
                backend: "local",
                state: "lost",
                url: None,
            });
        }
        self.archive_record_execution_end(job_id, attempt, index.execution_finished_at_ms)
            .await?;
        if self.build_data_backend(job.build_id).await? == LogArchiveBackend::Local {
            self.archive_record_local_summary(job_id, attempt, index)
                .await
                .map_err(archive_store_error)?;
            return Ok(ArchiveGrant {
                backend: "local",
                state: "pending",
                url: None,
            });
        }
        let s3 = self
            .s3
            .as_ref()
            .ok_or_else(|| Error::conflict("S3 日志后端未配置"))?;
        let key = self
            .archive_grant_s3(job_id, attempt, s3.prefix(), index)
            .await
            .map_err(archive_store_error)?;
        let url = key
            .map(|key| s3.presign_put(&key, 300))
            .transpose()
            .map_err(|e| Error::internal("签发日志归档直传 URL", &e))?;
        Ok(ArchiveGrant {
            backend: "s3",
            state: if url.is_some() { "pending" } else { "ready" },
            url,
        })
    }

    pub(crate) async fn complete_log_archive(
        &self,
        agent: i64,
        job_id: i64,
        attempt: i32,
    ) -> Result<(), Error> {
        let job = self
            .agent_job(agent, job_id)
            .await?
            .filter(|job| job.attempt == attempt)
            .ok_or_else(|| Error::resource_not_found(format!("任务 {job_id} 不存在")))?;
        if self.build_data_backend(job.build_id).await? != LogArchiveBackend::S3 {
            return Err(Error::conflict("本构建使用本地存储"));
        }
        self.archive_publish_s3(
            job_id,
            attempt,
            self.artifact_transfer_limits.copy_object_limit,
            self.artifact_transfer_limits.copy_part_size,
        )
        .await
        .map_err(archive_store_error)?;
        Ok(())
    }

    pub(crate) async fn prepare_log_archive_upload(
        &self,
        agent: i64,
        job_id: i64,
        attempt: i32,
    ) -> Result<(), Error> {
        let job = self
            .agent_job(agent, job_id)
            .await?
            .filter(|job| job.attempt == attempt)
            .ok_or_else(|| Error::resource_not_found(format!("任务 {job_id} 不存在")))?;
        if self.build_data_backend(job.build_id).await? != LogArchiveBackend::Local {
            return Err(Error::conflict("本构建使用 S3，请使用直传许可"));
        }
        self.archive_mark_pending(job_id, attempt)
            .await
            .map_err(|e| Error::internal("登记待归档日志", &e))?;
        Ok(())
    }

    pub(crate) async fn upload_log_archive(
        &self,
        job_id: i64,
        attempt: i32,
        index: &ArchiveIndex,
        size: u64,
        sha256: &str,
        mut stream: ByteStream,
    ) -> Result<(), Error> {
        let root = self.archive_root().join("tmp");
        self.archive_record_execution_end(job_id, attempt, index.execution_finished_at_ms)
            .await?;
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|e| Error::internal("创建日志归档临时目录", &e))?;
        let temp = root.join(format!(
            "{job_id}-{attempt}-{}.upload",
            sisyphus_store::database::now_ms()
        ));
        let result: Result<(), Error> = async {
            let mut file = tokio::fs::File::create(&temp)
                .await
                .map_err(|e| Error::internal("创建日志归档临时文件", &e))?;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| Error::internal("接收日志归档", &e))?;
                file.write_all(&chunk)
                    .await
                    .map_err(|e| Error::internal("写入日志归档", &e))?;
            }
            file.sync_all()
                .await
                .map_err(|e| Error::internal("同步日志归档", &e))?;
            drop(file);
            if let Err(error) = self
                .archive_publish(job_id, attempt, &temp, size, sha256, index)
                .await
            {
                return Err(match error {
                    sisyphus_store::database::StoreError::Conflict(message) => {
                        Error::conflict(message)
                    }
                    sisyphus_store::database::StoreError::Invalid(message) => Error::validation(
                        "日志归档参数非法",
                        vec![Issue {
                            path: "archive".into(),
                            message,
                        }],
                    ),
                    other => Error::internal("登记日志归档", &other),
                });
            }
            Ok(())
        }
        .await;
        let _ = tokio::fs::remove_file(&temp).await;
        result
    }

    pub(crate) async fn lose_log_archive(
        &self,
        job: i64,
        attempt: i32,
        reason: &str,
        actor: &str,
    ) -> Result<ArchiveStatus, Error> {
        let reason = reason.trim();
        if reason.is_empty() || reason.len() > 2000 {
            return Err(Error::validation(
                "必须填写丢失原因（最多 2000 字节）",
                vec![],
            ));
        }
        self.mark_log_archive_lost(job, attempt, reason, actor)
            .await?;
        if let Err(error) = self.cleanup_lost_archives().await {
            tracing::warn!(job, attempt, error = %error, "丢失日志正文清理失败，日常扫描重试");
        }
        self.archive_status(job, attempt)
            .await?
            .ok_or_else(|| Error::resource_not_found("日志归档不存在"))
    }
}
