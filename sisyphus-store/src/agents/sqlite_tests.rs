use super::*;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::builds::{BuildRepo, StartBuild, TriggerSource};
    use crate::execution::jobs::{JobRepo, NewJob};
    use crate::projects::repository::{NewProject, ProjectRepo, ScmType};
    use sisyphus_model::pipeline::Revision;
    use sisyphus_model::pipeline::{Job, Pipeline, Shell, Stage, Step};
    use sisyphus_model::validate::BuildSnapshot;

    /// 独立临时目录 + 已迁移库 + 预置项目（store 缝测试形态）。
    async fn fixture() -> (crate::test_tempdir::TempDir, SqlitePool) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(root).expect("临时目录");
        let pool = crate::SqliteStore::open(dir.path())
            .await
            .expect("open")
            .pool()
            .clone();
        (dir, pool)
    }

    fn new_agent(name: &str, system: &str, custom: &str) -> NewAgent {
        NewAgent {
            name: name.into(),
            token_hash: format!("sisa-hash-{name}"),
            system_labels: system.into(),
            custom_labels: custom.into(),
            max_concurrency: 1,
            register_code_hash: format!("code-hash-{name}"),
            register_code_expires_at: 1_700_000_000_000 + 24 * 60 * 60 * 1000,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_list_get_and_unique_name() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());

        let a = repo
            .create(new_agent(
                "linux-1",
                r#"["sisyphus/os=linux","sisyphus/arch=amd64"]"#,
                r#"["region=cn"]"#,
            ))
            .await
            .expect("建条目");
        assert!(a.id > 0);
        assert!(!a.online && !a.disabled);
        assert_eq!(a.max_concurrency, 1);
        assert!(a.last_seen_at.is_none(), "从未在线");
        assert_eq!(a.register_code_hash, "code-hash-linux-1");

        // 名称撞唯一约束。
        let err = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect_err("重名应拒绝");
        assert!(matches!(err, StoreError::Unique(_)));

        // 按名/按 id 读回等价。
        let by_id = repo.get(a.id).await.expect("查").expect("应存在");
        let by_name = repo
            .get_by_name("linux-1")
            .await
            .expect("查")
            .expect("应存在");
        assert_eq!(by_id, by_name);
        assert_eq!(
            by_name.all_labels().expect("标签"),
            vec![
                "sisyphus/os=linux".to_string(),
                "sisyphus/arch=amd64".to_string(),
                "region=cn".to_string(),
            ],
            "系统 + 自定义取并集"
        );

        let list = repo.list().await.expect("清单");
        assert_eq!(list.len(), 1);
        assert!(repo.get_by_name("nope").await.expect("查").is_none());
    }

    /// 票 #57 AC（store 缝）：注册码换 token 的查行面 + 原子兑码——
    /// 未兑可换（token 换新、置已用）、重兑返回 false（并发闸）、无效码
    /// None、有效期字段随建条目落定。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_code_redeem_is_one_time_and_rotates_token() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let agent = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建条目");
        assert!(!agent.register_code_used, "新建未兑");
        assert_eq!(
            agent.register_code_expires_at,
            Some(1_700_000_000_000 + 24 * 60 * 60 * 1000),
            "建条目即签 24h 有效期"
        );

        // 无效码：None。
        assert!(
            repo.find_by_register_code("code-hash-unknown")
                .await
                .expect("查")
                .is_none()
        );

        // 未兑可换：查行 → 原子兑码 → token 换新、置已用。
        let row = repo
            .find_by_register_code("code-hash-linux-1")
            .await
            .expect("查")
            .expect("应存在");
        assert_eq!(row.id, agent.id);
        assert!(
            repo.redeem_register_code(row.id, "sisa-hash-new", 1_700_000_000_000)
                .await
                .expect("兑码")
        );
        let after = repo.get(agent.id).await.expect("查").expect("应存在");
        assert!(after.register_code_used, "兑码后置已用");
        assert_eq!(after.token_hash, "sisa-hash-new", "token 换新");

        // 重兑：false（一次性防重放——并发双换的败者也走这条路）。
        assert!(
            !repo
                .redeem_register_code(agent.id, "sisa-hash-another", 1_700_000_000_000)
                .await
                .expect("重兑应 false")
        );

        // 过期码：false（原子闸含「未过期」条件——读后写前的 TOCTOU 关闭）。
        let expired = repo
            .create(new_agent("linux-2", "[]", "[]"))
            .await
            .expect("建 linux-2");
        sqlx::query("UPDATE agents SET register_code_expires_at = 100 WHERE id = ?")
            .bind(expired.id)
            .execute(&pool)
            .await
            .expect("拨过期");
        assert!(
            !repo
                .redeem_register_code(expired.id, "sisa-hash-expired", 1_000)
                .await
                .expect("过期应 false")
        );

        // 停用：false（原子闸含「未停用」条件）。
        let disabled = repo
            .create(new_agent("linux-3", "[]", "[]"))
            .await
            .expect("建 linux-3");
        repo.set_disabled(disabled.id, true).await.expect("停用");
        assert!(
            !repo
                .redeem_register_code(disabled.id, "sisa-hash-disabled", 1_000)
                .await
                .expect("停用应 false")
        );

        // 兑码后 token 认证面以新哈希命中、旧哈希失效。
        assert!(
            repo.find_active_by_hash("sisa-hash-new")
                .await
                .expect("认证")
                .is_some()
        );
        assert!(
            repo.find_active_by_hash("sisa-hash-linux-1")
                .await
                .expect("认证")
                .is_none(),
            "兑码即吊销旧 token（换新）"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lifecycle_online_offline_disable_and_spec_edit() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let agent = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建");

        // 上线：刷 last_seen、置 online、系统标签与建议并发更新。
        assert!(
            repo.mark_online(
                agent.id,
                r#"["sisyphus/os=linux","sisyphus/container=docker"]"#,
                Some(4),
                1_000,
            )
            .await
            .expect("上线")
        );
        let up = repo.get(agent.id).await.expect("查").expect("应存在");
        assert!(up.online);
        assert_eq!(up.last_seen_at, Some(1_000));
        assert_eq!(up.max_concurrency, 4, "注册上报建议值作初始值");
        assert!(up.system_labels.contains("sisyphus/container=docker"));

        // 心跳再刷新（建议并发 None 不动现有值）。
        assert!(
            repo.mark_online(agent.id, up.system_labels.as_str(), None, 2_000)
                .await
                .expect("心跳")
        );
        assert_eq!(
            repo.get(agent.id)
                .await
                .expect("查")
                .expect("应存在")
                .last_seen_at,
            Some(2_000)
        );

        // 离线：online 置 0、last_seen 刷新（运行中任务处置归 sched）。
        assert!(repo.mark_offline(agent.id, 3_000).await.expect("离线"));
        let down = repo.get(agent.id).await.expect("查").expect("应存在");
        assert!(!down.online);
        assert_eq!(down.last_seen_at, Some(3_000));

        // 编辑槽位与自定义标签。
        assert!(
            repo.update_spec(agent.id, 2, r#"["region=eu"]"#)
                .await
                .expect("编辑")
        );
        let edited = repo.get(agent.id).await.expect("查").expect("应存在");
        assert_eq!(edited.max_concurrency, 2);
        assert!(edited.custom_labels.contains("region=eu"));

        // 停用：踢线（认证面不命中）。
        assert!(repo.set_disabled(agent.id, true).await.expect("停用"));
        assert!(
            repo.find_active_by_hash("sisa-hash-linux-1")
                .await
                .expect("认证查")
                .is_none(),
            "停用即踢线"
        );
        // 启用后恢复认证。
        assert!(repo.set_disabled(agent.id, false).await.expect("启用"));
        assert!(
            repo.find_active_by_hash("sisa-hash-linux-1")
                .await
                .expect("认证查")
                .is_some()
        );
        assert!(
            repo.find_active_by_hash("sisa-hash-unknown")
                .await
                .expect("认证查")
                .is_none(),
            "未知哈希一律 None"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn has_slots_counts_inflight_tasks_until_terminal() {
        let (_dir, pool) = fixture().await;
        let agents = AgentRepo::new(pool.clone());
        let jobs = JobRepo::new(pool.clone());
        let agent = agents
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建");
        agents
            .mark_online(agent.id, "[]", None, 1_000)
            .await
            .expect("上线");

        assert!(agents.has_slots(agent.id).await.expect("槽位"), "空槽");

        // 建一个 queued 构建下两任务，调度到本 Agent。
        let project = ProjectRepo::new(pool.clone())
            .create(NewProject {
                name: "demo".into(),
                scm_type: ScmType::Git,
                scm_url: "https://example.com/repo".into(),
                default_branch: None,
            })
            .await
            .expect("建项目");
        let pipeline = Pipeline {
            name: "build".into(),
            parameters: vec![],
            env: vec![],
            notification: None,
            stages: vec![Stage {
                name: "build".into(),
                when: None,
                jobs: vec![Job {
                    name: "compile".into(),
                    exec_env: None,
                    labels: vec![],
                    when: None,
                    env: vec![],
                    allow_failure: false,
                    retry_count: 0,
                    timeout_minutes: 0,
                    artifact_uploads: vec![],
                    artifact_downloads: vec![],
                    caches: vec![],
                    secrets: vec![],
                    steps: vec![Step::Shell {
                        command: "cargo build".into(),
                        shell: Some(Shell::Bash),
                        when: None,
                    }],
                }],
            }],
            revision: None,
        };
        let build = BuildRepo::new(pool.clone())
            .start(StartBuild {
                project_id: project.id,
                pipeline_name: "build".into(),
                trigger: TriggerSource::Manual,
                trigger_detail: "{}".into(),
                data_backend: crate::execution::BuildDataBackend::Local,
                snapshot: BuildSnapshot::new(
                    pipeline,
                    Revision {
                        number: 1,
                        operator: "tester".into(),
                        at_ms: 1_000,
                    },
                ),
            })
            .await
            .expect("开始构建");
        let j1 = jobs
            .insert(NewJob {
                build_id: build.id,
                stage_index: 0,
                name: "j1".into(),
                attempt: 1,
                spec_json: None,
                agent_id: Some(agent.id),
                labels: vec![],
                timeout_minutes: 0,
                retry_count: 0,
                allow_failure: false,
            })
            .await
            .expect("j1");
        let j2 = jobs
            .insert(NewJob {
                build_id: build.id,
                stage_index: 0,
                name: "j2".into(),
                attempt: 1,
                spec_json: None,
                agent_id: Some(agent.id),
                labels: vec![],
                timeout_minutes: 0,
                retry_count: 0,
                allow_failure: false,
            })
            .await
            .expect("j2");

        // queued 不占槽；一个 running 占满单槽。
        jobs.transition(
            j1.id,
            crate::execution::jobs::JobStatus::Running,
            None,
            None,
            1_000,
        )
        .await
        .expect("j1 运行");
        assert!(!agents.has_slots(agent.id).await.expect("槽位"), "单槽被占");

        // 终态释放槽位。
        jobs.transition(
            j1.id,
            crate::execution::jobs::JobStatus::Succeeded,
            Some(0),
            None,
            2_000,
        )
        .await
        .expect("j1 完成");
        assert!(agents.has_slots(agent.id).await.expect("槽位"), "终态释放");

        // 离线/停用：无槽（即使有空位也不接新任务）。
        agents.mark_offline(agent.id, 3_000).await.expect("离线");
        assert!(!agents.has_slots(agent.id).await.expect("槽位"));
        agents
            .mark_online(agent.id, "[]", None, 4_000)
            .await
            .expect("上线");
        agents.set_disabled(agent.id, true).await.expect("停用");
        assert!(!agents.has_slots(agent.id).await.expect("槽位"));
        agents.set_disabled(agent.id, false).await.expect("启用");

        // 不存在的 Agent：无槽。
        assert!(!agents.has_slots(agent.id + 999).await.expect("槽位"));
        let _ = j2;
    }

    /// 票 #45 AC：标签 AND 全集匹配（含隐式容器标签的显式形态）——
    /// 纯标签匹配判据单测。
    #[test]
    fn matches_tags_is_and_semantics() {
        let agent = vec![
            "sisyphus/os=linux".to_string(),
            "sisyphus/arch=amd64".to_string(),
            "sisyphus/container=docker".to_string(),
        ];
        // 全部命中。
        assert!(AgentRepo::matches_tags(
            &agent,
            &[
                "sisyphus/os=linux".to_string(),
                "sisyphus/arch=amd64".to_string()
            ],
        ));
        // 容器任务（调用侧已追加隐式容器标签）命中。
        assert!(AgentRepo::matches_tags(
            &agent,
            &[
                "sisyphus/os=linux".to_string(),
                "sisyphus/container=docker".to_string(),
            ],
        ));
        // 缺一个即不命中（AND 全集，不是 OR）。
        assert!(!AgentRepo::matches_tags(
            &agent,
            &["sisyphus/os=windows".to_string()],
        ));
        // 空要求：任意 Agent 命中（无标签约束任务）。
        assert!(AgentRepo::matches_tags(&agent, &[]));
        assert!(AgentRepo::matches_tags(&[], &[]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn heartbeat_persists_disk_usage_labels_and_respects_disabled() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let agent = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建");

        // 心跳：置在线、刷 last_seen、整组替换系统标签、落磁盘占用。
        let disk = r#"{"volumes":[{"mount_point":"/","total_bytes":100,"free_bytes":40}],"cache_bytes":5,"workspace_bytes":10}"#;
        let ok = repo
            .heartbeat(
                agent.id,
                r#"["sisyphus/os=linux","sisyphus/arch=amd64","sisyphus/container=docker"]"#,
                Some(disk),
                1_000,
            )
            .await
            .expect("心跳");
        assert!(ok);
        let row = repo.get(agent.id).await.expect("查").expect("应存在");
        assert!(row.online);
        assert_eq!(row.last_seen_at, Some(1_000));
        assert!(row.system_labels.contains("sisyphus/container=docker"));
        assert_eq!(
            row.disk_usage().expect("磁盘占用").expect("应上报"),
            AgentDiskUsage {
                volumes: vec![VolumeUsage {
                    mount_point: "/".into(),
                    total_bytes: 100,
                    free_bytes: 40,
                }],
                cache_bytes: 5,
                workspace_bytes: 10,
            }
        );

        // 再次心跳不带上报：在线/标签刷新、旧磁盘占用保留。
        assert!(
            repo.heartbeat(agent.id, r#"["sisyphus/os=linux"]"#, None, 2_000)
                .await
                .expect("再心跳")
        );
        let row = repo.get(agent.id).await.expect("查").expect("应存在");
        assert_eq!(row.last_seen_at, Some(2_000));
        assert_eq!(row.system_labels, r#"["sisyphus/os=linux"]"#);
        assert!(
            row.disk_usage().expect("磁盘占用").is_some(),
            "None 上报不清旧值"
        );

        // 停用即踢线：停用 Agent 的心跳不生效（在线面立即拒——通道据此断开，
        // 不等待下次连接受拒）。
        assert!(repo.set_disabled(agent.id, true).await.expect("停用"));
        assert!(
            !repo
                .heartbeat(agent.id, "[]", None, 3_000)
                .await
                .expect("停用心跳"),
            "停用心跳应不生效"
        );
        let row = repo.get(agent.id).await.expect("查").expect("应存在");
        assert_eq!(row.last_seen_at, Some(2_000), "停用心跳不刷 last_seen");

        // 启用后心跳恢复生效。
        assert!(repo.set_disabled(agent.id, false).await.expect("启用"));
        assert!(
            repo.heartbeat(agent.id, "[]", None, 4_000)
                .await
                .expect("启用心跳")
        );

        // 不存在的 Agent：false。
        assert!(
            !repo
                .heartbeat(agent.id + 999, "[]", None, 5_000)
                .await
                .expect("不存在")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn list_online_filters_by_online_flag() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let a = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("a");
        repo.create(new_agent("linux-2", "[]", "[]"))
            .await
            .expect("b");

        assert!(repo.list_online().await.expect("在线清单").is_empty());
        repo.heartbeat(a.id, "[]", None, 1_000)
            .await
            .expect("a 上线");
        let online = repo.list_online().await.expect("在线清单");
        assert_eq!(online.len(), 1);
        assert_eq!(online[0].name, "linux-1");
    }

    /// 票 #45 AC：匹配查询——在线 + 空槽 + 标签 AND 全集命中才下发候选；
    /// 离线/停用/无槽/缺标签都不命中。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_job_respects_online_slots_and_tag_and_semantics() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let linux = repo
            .create(new_agent(
                "linux-1",
                r#"["sisyphus/os=linux","sisyphus/arch=amd64","sisyphus/container=docker"]"#,
                r#"["region=cn"]"#,
            ))
            .await
            .expect("linux");
        repo.mark_online(linux.id, linux.system_labels.as_str(), None, 1_000)
            .await
            .expect("上线");

        // 无标签约束任务：命中（空要求 AND 恒真）。
        assert_eq!(repo.match_job(&[]).await.expect("匹配"), Some(linux.id));

        // 系统标签 + 自定义标签要求都命中（AND 全集跨两层标签）。
        let required = vec![
            "sisyphus/os=linux".to_string(),
            "sisyphus/container=docker".to_string(),
            "region=cn".to_string(),
        ];
        assert_eq!(
            repo.match_job(&required).await.expect("匹配"),
            Some(linux.id)
        );

        // 缺任一标签：无匹配（无限等待，sched 标注缺失标签）。
        let missing = vec!["sisyphus/os=linux".to_string(), "gpu=nvidia".to_string()];
        assert_eq!(repo.match_job(&missing).await.expect("匹配"), None);

        // 离线：不接新任务（标签全命中也不行）。
        repo.mark_offline(linux.id, 2_000).await.expect("离线");
        assert_eq!(repo.match_job(&required).await.expect("匹配"), None);

        // 在线后无槽：不命中。
        repo.mark_online(linux.id, linux.system_labels.as_str(), None, 3_000)
            .await
            .expect("上线");
        assert_eq!(linux.max_concurrency, 1, "单槽");
        // 借 jobs 表占满唯一槽位（在线 + 单槽 + 一任务 running）。
        let project = ProjectRepo::new(pool.clone())
            .create(NewProject {
                name: "demo".into(),
                scm_type: ScmType::Git,
                scm_url: "https://example.com/repo".into(),
                default_branch: None,
            })
            .await
            .expect("建项目");
        let pipeline = Pipeline {
            name: "build".into(),
            parameters: vec![],
            env: vec![],
            notification: None,
            stages: vec![Stage {
                name: "build".into(),
                when: None,
                jobs: vec![Job {
                    name: "compile".into(),
                    exec_env: None,
                    labels: vec![],
                    when: None,
                    env: vec![],
                    allow_failure: false,
                    retry_count: 0,
                    timeout_minutes: 0,
                    artifact_uploads: vec![],
                    artifact_downloads: vec![],
                    caches: vec![],
                    secrets: vec![],
                    steps: vec![Step::Shell {
                        command: "cargo build".into(),
                        shell: Some(Shell::Bash),
                        when: None,
                    }],
                }],
            }],
            revision: None,
        };
        let build = BuildRepo::new(pool.clone())
            .start(StartBuild {
                project_id: project.id,
                pipeline_name: "build".into(),
                trigger: TriggerSource::Manual,
                trigger_detail: "{}".into(),
                data_backend: crate::execution::BuildDataBackend::Local,
                snapshot: BuildSnapshot::new(
                    pipeline,
                    Revision {
                        number: 1,
                        operator: "tester".into(),
                        at_ms: 1_000,
                    },
                ),
            })
            .await
            .expect("开始构建");
        let j1 = JobRepo::new(pool.clone())
            .insert(NewJob {
                build_id: build.id,
                stage_index: 0,
                name: "j1".into(),
                attempt: 1,
                spec_json: None,
                agent_id: Some(linux.id),
                labels: vec![],
                timeout_minutes: 0,
                retry_count: 0,
                allow_failure: false,
            })
            .await
            .expect("j1");
        JobRepo::new(pool.clone())
            .transition(
                j1.id,
                crate::execution::jobs::JobStatus::Running,
                None,
                None,
                4_000,
            )
            .await
            .expect("j1 运行");
        assert_eq!(
            repo.match_job(&required).await.expect("匹配"),
            None,
            "无空槽不命中"
        );
        // 终态释放后恢复命中。
        JobRepo::new(pool.clone())
            .transition(
                j1.id,
                crate::execution::jobs::JobStatus::Succeeded,
                Some(0),
                None,
                5_000,
            )
            .await
            .expect("j1 完成");
        assert_eq!(
            repo.match_job(&required).await.expect("匹配"),
            Some(linux.id)
        );

        // 停用：不命中；启用恢复。
        repo.set_disabled(linux.id, true).await.expect("停用");
        assert_eq!(repo.match_job(&required).await.expect("匹配"), None);
        repo.set_disabled(linux.id, false).await.expect("启用");
        assert_eq!(
            repo.match_job(&required).await.expect("匹配"),
            Some(linux.id)
        );

        // 无任何 Agent 的库：None（先清引用它的 jobs 再清 agents——外键）。
        sqlx::query("DELETE FROM jobs")
            .execute(&pool)
            .await
            .expect("清 jobs");
        sqlx::query("DELETE FROM agents")
            .execute(&pool)
            .await
            .expect("清 agents");
        assert_eq!(repo.match_job(&[]).await.expect("匹配"), None);
    }

    /// 票 B2c-T4：候选匹配面——`match_candidates` 返回全部候选（在线 + 空槽 +
    /// 标签 AND），`id` 偏好优先；sched 下发失败重试同一 Agent 用。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_candidates_returns_ordered_preferred_first() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let linux = repo
            .create(new_agent("linux-1", r#"["sisyphus/os=linux"]"#, "[]"))
            .await
            .expect("linux");
        let mac = repo
            .create(new_agent("mac-1", r#"["sisyphus/os=macos"]"#, "[]"))
            .await
            .expect("mac");
        repo.mark_online(linux.id, linux.system_labels.as_str(), None, 1_000)
            .await
            .expect("linux 上线");
        repo.mark_online(mac.id, mac.system_labels.as_str(), None, 1_000)
            .await
            .expect("mac 上线");

        let linux_req = vec!["sisyphus/os=linux".to_string()];
        assert_eq!(
            repo.match_candidates(None, &linux_req).await.expect("候选"),
            vec![linux.id],
            "只有 linux 命中"
        );
        // id 偏好：首候选优先（即使在线清单里排后）。
        assert_eq!(
            repo.match_candidates(Some(linux.id), &[])
                .await
                .expect("候选"),
            vec![linux.id, mac.id],
            "无标签约束：两者候选，偏好者排前"
        );

        // 离线/停用/无槽过滤照旧（候选集不包含不可调度者）。
        repo.mark_offline(mac.id, 2_000).await.expect("mac 离线");
        assert_eq!(
            repo.match_candidates(None, &[]).await.expect("候选"),
            vec![linux.id],
            "离线 Agent 不在候选"
        );
    }

    // -----------------------------------------------------------------------
    // 升级面（票 B5-T4 / #76，ADR-0017）：版本落库 / 升级状态 / 待补发指令 /
    // 排空与版本不兼容的派发门。
    // -----------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_version_round_trips_as_json() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let agent = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建");
        // 新建从未握手：版本为空。
        assert!(
            repo.get(agent.id)
                .await
                .unwrap()
                .unwrap()
                .agent_version
                .is_none(),
            "新建 Agent 无版本"
        );

        // 落 0.1.0 → 读回等价。
        let v010 = AgentVersion {
            major: 0,
            minor: 1,
            patch: 0,
        };
        assert!(
            repo.set_agent_version(agent.id, &v010)
                .await
                .expect("落版本")
        );
        assert_eq!(
            repo.get(agent.id)
                .await
                .unwrap()
                .unwrap()
                .agent_version()
                .unwrap(),
            Some(v010)
        );

        // 再落 0.0.5（升级/降级回退后）覆盖。
        let v095 = AgentVersion {
            major: 0,
            minor: 0,
            patch: 5,
        };
        repo.set_agent_version(agent.id, &v095)
            .await
            .expect("覆盖版本");
        assert_eq!(
            repo.get(agent.id)
                .await
                .unwrap()
                .unwrap()
                .agent_version()
                .unwrap(),
            Some(v095)
        );

        // 不存在的 Agent：false。
        assert!(
            !repo
                .set_agent_version(agent.id + 999, &v010)
                .await
                .expect("不存在")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upgrade_status_set_clear_and_error_preserved() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let agent = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建");

        // 排空阶段落定。
        repo.set_upgrade_status(agent.id, "draining", None)
            .await
            .expect("排空");
        let row = repo.get(agent.id).await.unwrap().unwrap();
        assert_eq!(row.upgrade_phase.as_deref(), Some("draining"));
        assert!(row.upgrade_error.is_none());

        // 下载阶段带错误（模拟下载失败：phase 仍 downloading，error 记因）。
        repo.set_upgrade_status(agent.id, "downloading", Some("下载失败：超时"))
            .await
            .expect("下载");
        let row = repo.get(agent.id).await.unwrap().unwrap();
        assert_eq!(row.upgrade_phase.as_deref(), Some("downloading"));
        assert_eq!(row.upgrade_error.as_deref(), Some("下载失败：超时"));

        // 再次上报不带 error：COALESCE 保留旧 error（不清空）。
        repo.set_upgrade_status(agent.id, "downloading", None)
            .await
            .expect("再报");
        let row = repo.get(agent.id).await.unwrap().unwrap();
        assert_eq!(
            row.upgrade_error.as_deref(),
            Some("下载失败：超时"),
            "None 上报不清旧 error"
        );

        // 清升级状态：phase/error 双空。
        repo.clear_upgrade_state(agent.id).await.expect("清");
        let row = repo.get(agent.id).await.unwrap().unwrap();
        assert!(row.upgrade_phase.is_none() && row.upgrade_error.is_none());
    }

    /// 票 #76 AC：升级指令持久化 + 离线补发视图——待补发指令落库可读，收到
    /// 首条 UpgradeStatus 回执（upgrade_phase 置位）即移出补发视图，clear
    /// 清空。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pending_upgrade_resend_view_tracks_until_acked() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let a = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("a");
        let b = repo
            .create(new_agent("linux-2", "[]", "[]"))
            .await
            .expect("b");

        let cmd = PendingUpgrade {
            package_name: "sisyphus-agent-0.1.0-linux-x86_64.tar.gz".into(),
            sha256: "abc123".into(),
            download_url: "/api/v1/agent/upgrade-packages/sisyphus-agent-0.1.0-linux-x86_64.tar.gz"
                .into(),
        };

        // 两条待补发：补发视图含 a、b（按 id 排序）。
        repo.set_pending_upgrade(a.id, &cmd)
            .await
            .expect("a 待补发");
        repo.set_pending_upgrade(b.id, &cmd)
            .await
            .expect("b 待补发");
        let view = repo.pending_upgrade_resend().await.expect("补发视图");
        assert_eq!(view.len(), 2);
        assert_eq!(view[0].0, a.id);
        assert_eq!(view[1].0, b.id);
        assert_eq!(view[0].1, cmd);

        // 收到 a 的首条回执（upgrade_phase 置位）→ a 移出补发视图（不再重发，
        // 避免对正在升级的 Agent 重发非幂等指令）。
        repo.set_upgrade_status(a.id, "draining", None)
            .await
            .expect("a 收到回执");
        let view = repo.pending_upgrade_resend().await.expect("补发视图");
        assert_eq!(view.len(), 1, "a 已回执不再补发");
        assert_eq!(view[0].0, b.id);

        // 单 Agent 取待补发：b 有、a 有 pending 但 phase 已置——按 Agent 取仍读得到
        // pending（pending_upgrade_for 读列原值，不过滤 phase）。
        assert!(
            repo.pending_upgrade_for(a.id).await.unwrap().is_some(),
            "pending_upgrade_for 读列原值（phase 已置也仍在列里，直到显式 clear）"
        );

        // 清 b 的待补发：补发视图空。
        repo.clear_pending_upgrade(b.id).await.expect("清 b");
        assert!(repo.pending_upgrade_resend().await.unwrap().is_empty());

        // 清 a 的待补发 + 清升级状态：彻底干净。
        repo.clear_pending_upgrade(a.id).await.expect("清 a");
        repo.clear_upgrade_state(a.id).await.expect("a 清状态");
        assert!(
            repo.get(a.id)
                .await
                .unwrap()
                .unwrap()
                .pending_upgrade
                .is_none()
        );
    }

    /// 票 #76 AC：排空中 Agent 不接新任务（调度断言）——upgrade_phase=draining
    /// 或 pending_upgrade 已记的在线 Agent 不进 match_candidates 候选。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_candidates_skips_draining_agent() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let agent = repo
            .create(new_agent("linux-1", "[]", "[]"))
            .await
            .expect("建");
        repo.mark_online(agent.id, "[]", None, 1_000)
            .await
            .expect("上线");

        // 在线 + 无标签约束：本应命中。
        assert_eq!(
            repo.match_candidates(None, &[]).await.unwrap(),
            vec![agent.id],
            "基线：在线可派发"
        );

        // 排空阶段：不进候选（在线但不可派发）。
        repo.set_upgrade_status(agent.id, "draining", None)
            .await
            .expect("排空");
        assert!(
            repo.match_candidates(None, &[]).await.unwrap().is_empty(),
            "排空中 Agent 不接新任务"
        );

        // 有待补发指令（pending 已记、phase 仍空）：同样不进候选（即将排空）。
        repo.clear_upgrade_state(agent.id).await.expect("清状态");
        repo.set_pending_upgrade(
            agent.id,
            &PendingUpgrade {
                package_name: "p".into(),
                sha256: "s".into(),
                download_url: "/u".into(),
            },
        )
        .await
        .expect("待补发");
        assert!(
            repo.match_candidates(None, &[]).await.unwrap().is_empty(),
            "有待补发升级指令的 Agent 不接新任务"
        );

        // fallback 阶段：回到可派发（升级失败回退旧版本继续跑）。
        repo.clear_pending_upgrade(agent.id)
            .await
            .expect("清待补发");
        repo.set_upgrade_status(agent.id, "fallback", Some("退回 .old"))
            .await
            .expect("回退");
        assert_eq!(
            repo.match_candidates(None, &[]).await.unwrap(),
            vec![agent.id],
            "fallback 后恢复可派发"
        );
    }

    /// 票 #76 AC：版本不兼容 Agent 任务面拒连（无派发）+ 升级面保留——
    /// agent_version 过新（0.2.0 vs Server 0.1.0）的在线 Agent 不进候选；
    /// 窗口内（0.0.0 / 0.1.0）正常派发。版本不兼容 ≠ 离线（dispatchable 据此
    /// 区分，UI 四态派生消费）。
    ///
    /// 当前发行 0.1.0 的 N-1 下界是 0.0.0，无更低 semver，过旧路径不可达；
    /// 过旧算法由 proto 窗口测试覆盖。此处用过新版本走同一 `version_incompatible` 门。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_candidates_skips_version_incompatible_agent() {
        let (_dir, pool) = fixture().await;
        let repo = AgentRepo::new(pool.clone());
        let server = repo.server_version();
        assert_eq!(
            server,
            AgentVersion {
                major: 0,
                minor: 1,
                patch: 0
            }
        );

        let too_new = repo
            .create(new_agent("new-1", "[]", "[]"))
            .await
            .expect("new");
        let in_window = repo
            .create(new_agent("ok-1", "[]", "[]"))
            .await
            .expect("ok");
        for a in [&too_new, &in_window] {
            repo.mark_online(a.id, "[]", None, 1_000)
                .await
                .expect("上线");
        }
        repo.set_agent_version(
            too_new.id,
            &AgentVersion {
                major: 0,
                minor: 2,
                patch: 0,
            },
        )
        .await
        .expect("落过新版本");
        repo.set_agent_version(
            in_window.id,
            &AgentVersion {
                major: 0,
                minor: 0,
                patch: 0,
            },
        )
        .await
        .expect("落窗口内版本");

        // 派生谓词：过新 Agent 在线但 dispatchable=false（版本不兼容，非离线）；
        // 窗口内 Agent dispatchable=true。
        let new_row = repo.get(too_new.id).await.unwrap().unwrap();
        let ok_row = repo.get(in_window.id).await.unwrap().unwrap();
        assert!(new_row.online, "过新 Agent 仍在线");
        assert!(
            !new_row.dispatchable(&server).unwrap(),
            "过新 Agent 不可派发"
        );
        assert!(new_row.version_incompatible(&server).unwrap());
        assert!(
            !ok_row.version_incompatible(&server).unwrap(),
            "0.0.0 在窗口内"
        );
        assert!(ok_row.dispatchable(&server).unwrap());

        // 候选只含窗口内 Agent（过新者被版本门滤掉）。
        assert_eq!(
            repo.match_candidates(None, &[]).await.unwrap(),
            vec![in_window.id],
            "过新 Agent 不进候选、窗口内 Agent 进"
        );

        // 升级面保留契约点：不兼容 Agent 行仍在线/可管理作可观察侧证。
        assert!(repo.get(too_new.id).await.unwrap().unwrap().online);
    }
}
