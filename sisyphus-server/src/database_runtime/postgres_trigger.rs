//! PostgreSQL cron and SCM poll trigger progression.

use sisyphus_persistence::postgres::BusinessManagement;
use std::{path::PathBuf, sync::Arc};

use sisyphus_storage::{
    database::{StoreError, now_ms},
    execution::builds::TriggerSource,
    postgres::PgStore,
    projects::{
        repository::{Project, ScmType},
        triggers::{TriggerKind, TriggerRow},
    },
};

use super::{Runtime, postgres_engine::PgEngine};
use crate::{
    engine::TriggerDetail,
    scm::{self, ScmBins, ScmProbe},
    secrets::load_master_key,
    trigger::{CronSpec, PollSpec, TRIGGER_LOOP_INTERVAL, latest_cron_fire, parse_cron_schedule},
};

pub(super) struct PgTriggerEngine {
    store: PgStore,
    engine: PgEngine,
    probe: Arc<dyn ScmProbe>,
}

impl PgTriggerEngine {
    pub(super) fn new(store: PgStore, master_key_path: PathBuf, probe: Arc<dyn ScmProbe>) -> Self {
        let engine = PgEngine::new(store.clone(), master_key_path);
        Self {
            store,
            engine,
            probe,
        }
    }

    pub(super) async fn tick(&self, now: i64) -> Result<(), StoreError> {
        for trigger in self
            .store
            .business_management()
            .list_enabled_triggers()
            .await?
        {
            let result = match trigger.kind {
                TriggerKind::Cron => self.tick_cron(&trigger, now).await,
                TriggerKind::Poll => self.tick_poll(&trigger, now).await,
            };
            if let Err(error) = result {
                tracing::warn!(trigger_id=trigger.id, %error, "PostgreSQL trigger scan failed");
            }
        }
        Ok(())
    }

    async fn tick_cron(&self, trigger: &TriggerRow, now: i64) -> Result<(), StoreError> {
        let Ok(spec) = CronSpec::parse(&trigger.spec) else {
            tracing::warn!(trigger_id = trigger.id, "invalid PostgreSQL cron spec");
            return Ok(());
        };
        let Ok(schedule) = parse_cron_schedule(&spec.expr) else {
            return Ok(());
        };
        let last = trigger.last_probe_at.unwrap_or(trigger.created_at);
        let Some(due) = latest_cron_fire(&schedule, last, now) else {
            return Ok(());
        };
        let Some(project) = self
            .store
            .business_management()
            .get_project_by_id(trigger.project_id)
            .await?
        else {
            return Ok(());
        };
        self.engine
            .start(
                &project.name,
                &trigger.pipeline_name,
                TriggerSource::Cron,
                TriggerDetail {
                    by: "cron".into(),
                    branch: project.default_branch,
                    commit: None,
                    revision: None,
                    params: vec![],
                },
            )
            .await?;
        self.store
            .business_management()
            .record_trigger_probe(trigger.id, due, None)
            .await?;
        Ok(())
    }

    async fn tick_poll(&self, trigger: &TriggerRow, now: i64) -> Result<(), StoreError> {
        let Ok(spec) = PollSpec::parse(&trigger.spec) else {
            tracing::warn!(trigger_id = trigger.id, "invalid PostgreSQL poll spec");
            return Ok(());
        };
        if now - trigger.last_probe_at.unwrap_or(0) < spec.interval_ms() {
            return Ok(());
        }
        let management = self.store.business_management();
        let Some(project) = management.get_project_by_id(trigger.project_id).await? else {
            return Ok(());
        };
        match self.probe.probe_head(&project).await {
            Err(error) => {
                management
                    .record_trigger_probe(trigger.id, now, Some(&error))
                    .await?;
            }
            Ok(None) => {
                management
                    .record_trigger_probe(trigger.id, now, None)
                    .await?;
            }
            Ok(Some(head)) if trigger.baseline_commit.is_none() => {
                management
                    .record_trigger_baseline(trigger.id, &head, now)
                    .await?;
            }
            Ok(Some(head)) if trigger.baseline_commit.as_deref() == Some(&head) => {
                management
                    .record_trigger_probe(trigger.id, now, None)
                    .await?;
            }
            Ok(Some(head)) => {
                let (commit, revision) = match project.scm_type {
                    ScmType::Git => (Some(head.clone()), None),
                    ScmType::Svn => (None, Some(head.clone())),
                    ScmType::None => (None, None),
                };
                let detail = TriggerDetail {
                    by: "poll".into(),
                    branch: project.default_branch,
                    commit,
                    revision,
                    params: vec![],
                };
                match self
                    .engine
                    .start(
                        &project.name,
                        &trigger.pipeline_name,
                        TriggerSource::Poll,
                        detail,
                    )
                    .await
                {
                    Ok(_) => {
                        management
                            .record_trigger_baseline(trigger.id, &head, now)
                            .await?;
                    }
                    Err(error) => {
                        management
                            .record_trigger_probe(
                                trigger.id,
                                now,
                                Some(&format!("触发构建失败：{error}")),
                            )
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }
}

struct PgScmProbe {
    store: PgStore,
    master_key_path: PathBuf,
    bins: ScmBins,
}

#[tonic::async_trait]
impl ScmProbe for PgScmProbe {
    async fn probe_head(&self, project: &Project) -> Result<Option<String>, String> {
        let credential = self
            .store
            .business_management()
            .get_scm_credential(project.id)
            .await
            .map_err(|error| format!("读取 SCM 凭据失败：{error}"))?;
        let key = load_master_key(&self.master_key_path).map_err(|error| error.to_string())?;
        let plain = scm::resolve_plain_cred(credential, &key)?;
        match project.scm_type {
            ScmType::Git => scm::git_ls_remote_head(&project.scm_url, plain.as_ref(), &self.bins)
                .await
                .map(|(sha, _)| sha)
                .map_err(|error| error.message()),
            ScmType::Svn => scm::svn_info_revision(&project.scm_url, plain.as_ref(), &self.bins)
                .await
                .map_err(|error| error.message()),
            ScmType::None => Ok(None),
        }
    }
}

pub(super) async fn run(runtime: Runtime) {
    let mut ticker = tokio::time::interval(TRIGGER_LOOP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let Some(store) = runtime.postgres.read().await.clone() else {
            continue;
        };
        if crate::database_runtime::auth_store(&store)
            .setup_needed()
            .await
            .unwrap_or(true)
        {
            continue;
        }
        let probe = Arc::new(PgScmProbe {
            store: store.clone(),
            master_key_path: runtime.config.master_key_path.clone(),
            bins: ScmBins::default(),
        });
        let engine = PgTriggerEngine::new(store, runtime.config.master_key_path.clone(), probe);
        if let Err(error) = engine.tick(now_ms()).await {
            tracing::warn!(%error, "PostgreSQL trigger loop failed");
        }
    }
}
