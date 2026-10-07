//! PostgreSQL background object maintenance; no HTTP adapter dependencies.
use super::Runtime;
use sisyphus_store::artifacts::postgres_deletions::DeletionScope;
use sisyphus_store::object_store::{ObjectClass, ObjectPhase, artifact_blob_name, object_key};

/// Process one durable deletion job; object deletion is safe to repeat after restart.
pub(super) async fn run_deletion_once(
    runtime: &Runtime,
) -> Result<bool, sisyphus_store::database::StoreError> {
    let persistence = runtime.persistence.read().await.clone().ok_or_else(|| {
        sisyphus_store::database::StoreError::Conflict("PostgreSQL 持久化尚未就绪".into())
    })?;
    let Some(job) = runtime
        .object_app
        .claim_deletion(sisyphus_storage::database::now_ms())
        .await?
    else {
        return Ok(false);
    };
    let result: Result<(), String> = async {
        let keys = runtime
            .object_app
            .deletion_object_keys(&job)
            .await
            .map_err(|e| e.to_string())?;
        let multipart = runtime
            .object_app
            .deletion_multipart_uploads(&job)
            .await
            .map_err(|e| e.to_string())?;
        let pending = runtime
            .object_app
            .deletion_pending_objects(&job)
            .await
            .map_err(|e| e.to_string())?;
        if job.scope == DeletionScope::Project {
            for id in runtime
                .object_app
                .deletion_project_build_ids(job.project_id)
                .await
                .map_err(|e| e.to_string())?
            {
                persistence
                    .delete_build_data(
                        &runtime.config.data_dir.join("artifacts"),
                        id,
                        runtime.s3.as_deref(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        if (!keys.is_empty() || !multipart.is_empty() || !pending.is_empty())
            && runtime.s3.is_none()
        {
            return Err("S3 后端未配置，无法删除对象".into());
        }
        if let Some(s3) = &runtime.s3 {
            for upload in multipart {
                if !upload.completed {
                    s3.abort_multipart_upload(&upload.object_key, &upload.upload_id)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                s3.delete_object(&upload.object_key)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            for artifact in pending {
                let blob = artifact_blob_name(
                    artifact.build_id,
                    artifact.job_id,
                    artifact.attempt,
                    &artifact.name,
                );
                let key = object_key(
                    s3.prefix(),
                    ObjectClass::Artifacts,
                    ObjectPhase::Temporary,
                    &blob,
                );
                s3.delete_object(&key).await.map_err(|e| e.to_string())?;
            }
            for key in keys {
                s3.delete_object(&key).await.map_err(|e| e.to_string())?;
            }
        }
        runtime
            .object_app
            .complete_deletion(&job)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        runtime.object_app.fail_deletion(job.id, &error).await?;
    }
    Ok(true)
}

pub(in crate::postgres) async fn run(runtime: Runtime) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        ticker.tick().await;
        let Some(store) = runtime.persistence.read().await.clone() else {
            continue;
        };
        if crate::postgres::auth_store(&store)
            .setup_needed()
            .await
            .unwrap_or(true)
        {
            continue;
        }
        if let Err(error) = cleanup_multipart(&runtime).await {
            tracing::warn!(%error, "PostgreSQL 过期分片上传清理失败");
        }
        loop {
            match run_deletion_once(&runtime).await {
                Ok(true) => continue,
                Ok(false) => break,
                Err(error) => {
                    tracing::warn!(%error, "PostgreSQL 删除扫描失败");
                    break;
                }
            }
        }
    }
}

async fn cleanup_multipart(runtime: &Runtime) -> Result<(), sisyphus_store::database::StoreError> {
    let Some(s3) = &runtime.s3 else { return Ok(()) };
    let persistence = runtime.persistence.read().await.clone().ok_or_else(|| {
        sisyphus_store::database::StoreError::Conflict("PostgreSQL 持久化尚未就绪".into())
    })?;
    let repo = persistence.artifacts(runtime.effective_settings.runtime.retention_days);
    sisyphus_store::artifacts::publication::ArtifactPublication::new(&repo)
        .cleanup_expired_postgres(s3.as_ref())
        .await
}
