//! 概览快照的业务持久化实现由 sisyphus-store 提供。
pub use sisyphus_store::snapshot::*;

#[cfg(test)]
mod tests {
    use super::*;
    use sisyphus_store::projects::repository::NewProject;
    use sisyphus_store::projects::repository::ProjectRepo;
    use sisyphus_store::projects::repository::ScmType;
    use sqlx::SqlitePool;

    /// 临时库 + 项目行（store 缝测试形态）。
    async fn fixture() -> (crate::test_tempdir::TempDir, SqlitePool) {
        let dir = crate::test_tempdir::tempdir().expect("临时数据目录");
        crate::config::Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            crate::config::Overrides::default(),
            crate::config::Overrides::default(),
        )
        .expect("目录布局");
        let pool = crate::sqlite_fixture::migrated_pool(dir.path())
            .await
            .expect("bootstrap");
        ProjectRepo::new(pool.clone())
            .create(NewProject {
                name: "demo".into(),
                scm_type: ScmType::Git,
                scm_url: "https://example.com/repo".into(),
                default_branch: Some("main".into()),
            })
            .await
            .expect("建项目");
        (dir, pool)
    }

    async fn snapshot(pool: &SqlitePool) -> Snapshot {
        let agents = sisyphus_store::agents::sqlite::AgentRepo::new(pool.clone());
        let stats = agents.snapshot_stats().await.expect("Agent 统计");
        sisyphus_store::SqliteStore::from_database(
            sisyphus_storage::database::SqliteDatabase::from_pool(pool.clone()),
        )
        .snapshot(stats)
        .await
        .expect("快照")
    }

    #[test]
    fn classify_maps_waiting_details_to_fixed_reasons() {
        assert_eq!(
            classify(Some("等待匹配 agent：无在线 agent")),
            "no_online_agent"
        );
        assert_eq!(
            classify(Some("等待匹配 agent：缺标签 gpu=nvidia")),
            "missing_labels"
        );
        assert_eq!(
            classify(Some("等待匹配 agent：在线 agent 无空槽")),
            "no_slot"
        );
        assert_eq!(classify(Some("下发失败：x")), "uncategorized");
        assert_eq!(classify(None), "uncategorized");
    }

    /// 空库快照：全部零值 + 无警示态（stat 卡全量真值的空态）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compute_empty_is_all_zero() {
        let (_dir, pool) = fixture().await;
        let snap = snapshot(&pool).await;
        assert_eq!(snap.queue_depth(), 0);
        assert_eq!(snap.agents_online, 0);
        assert_eq!(snap.agents_total, 0);
        assert_eq!(snap.slots_used, 0);
        assert_eq!(snap.slots_total, 0);
        assert_eq!(snap.artifact_bytes, 0);
        assert_eq!(snap.log_bytes, 0);
        assert!(!snap.has_no_match);
        assert!(!snap.has_offline_agent);
        assert!(!snap.has_draining_incompatible);
    }

    /// 队列深度 + 原因分类（直插 queued 任务行，waiting_detail 各异）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compute_aggregates_queue_by_reason() {
        let (_dir, pool) = fixture().await;
        let build_id = insert_build(&pool, 1, "release", 1).await;
        for (i, detail) in [
            Some("等待匹配 agent：缺标签 gpu=nvidia"),
            Some("等待匹配 agent：缺标签 gpu=nvidia"),
            Some("等待匹配 agent：无在线 agent"),
            Some("等待匹配 agent：在线 agent 无空槽"),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            insert_job(&pool, build_id, &format!("j{i}"), "queued", detail).await;
        }

        let snap = snapshot(&pool).await;
        assert_eq!(snap.queue_depth(), 5, "全部 queued 计入");
        assert_eq!(snap.queue.get("missing_labels"), Some(&2));
        assert_eq!(snap.queue.get("no_online_agent"), Some(&1));
        assert_eq!(snap.queue.get("no_slot"), Some(&1));
        assert_eq!(snap.queue.get("uncategorized"), Some(&1));
        assert!(snap.has_no_match, "存在无匹配原因任务 → 警示");
    }

    /// 警示语义：no_slot（有匹配 agent 但无空槽）不算「无匹配」——调度仍会
    /// 推进，不该点亮 `has_no_match`（spec：警示 = 匹配不上，票 B5-T7）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compute_no_slot_alone_does_not_flag_no_match() {
        let (_dir, pool) = fixture().await;
        let build_id = insert_build(&pool, 1, "release", 1).await;
        insert_job(
            &pool,
            build_id,
            "j0",
            "queued",
            Some("等待匹配 agent：在线 agent 无空槽"),
        )
        .await;

        let snap = snapshot(&pool).await;
        assert_eq!(snap.queue.get("no_slot"), Some(&1));
        assert!(!snap.has_no_match, "仅 no_slot 排队不点亮无匹配警示");
    }

    /// 警示态：离线 Agent / 排空 Agent 推导（停用 Agent 离线不计）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compute_detects_offline_and_draining_alerts() {
        let (_dir, pool) = fixture().await;
        let agents = sisyphus_store::agents::sqlite::AgentRepo::new(pool.clone());
        // 启用但离线 → has_offline_agent。
        let offline = agents
            .create(sisyphus_store::agents::sqlite::NewAgent {
                name: "linux-offline".into(),
                token_hash: "sisa-hash-offline".into(),
                system_labels: "[]".into(),
                custom_labels: "[]".into(),
                max_concurrency: 1,
                register_code_hash: "code-hash-offline".into(),
                register_code_expires_at: 1_700_000_000_000,
            })
            .await
            .expect("建 Agent");
        let snap = snapshot(&pool).await;
        assert!(snap.has_offline_agent, "启用但离线 → 警示");
        assert_eq!(snap.agents_total, 1);
        assert_eq!(snap.agents_online, 0);

        // 停用 Agent 离线不计（预期态）。
        agents.set_disabled(offline.id, true).await.expect("停用");
        let snap = snapshot(&pool).await;
        assert!(!snap.has_offline_agent, "停用离线是预期态");
        assert_eq!(snap.agents_total, 1, "总数含停用");

        // 排空 Agent（在线 + pending_upgrade）→ has_draining_incompatible。
        agents.set_disabled(offline.id, false).await.expect("启用");
        agents
            .mark_online(offline.id, "[]", None, 1_000)
            .await
            .expect("上线");
        agents
            .set_pending_upgrade(
                offline.id,
                &sisyphus_store::agents::sqlite::PendingUpgrade {
                    package_name: "sisyphus-agent-0.1.0-linux-x86_64.tar.gz".into(),
                    sha256: "abc".into(),
                    download_url: "/api/v1/agent/upgrade-packages/x".into(),
                },
            )
            .await
            .expect("待升级");
        let snap = snapshot(&pool).await;
        assert!(snap.has_draining_incompatible, "排空 Agent → 警示");
        assert_eq!(snap.agents_online, 1);
    }

    /// 构建终态计数（全量 + 当天）+ 产物/日志字节占用。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compute_counts_terminals_and_storage_bytes() {
        let (_dir, pool) = fixture().await;
        let b1 = insert_build(&pool, 1, "release", 1).await;
        let b2 = insert_build(&pool, 1, "release", 2).await;
        let b3 = insert_build(&pool, 1, "release", 3).await;
        let now = chrono::Local::now().timestamp_millis();
        set_build_status_at(&pool, b1, "succeeded", now).await;
        set_build_status_at(&pool, b2, "failed", now).await;
        set_build_status(&pool, b3, "succeeded").await;

        // 产物元数据（size 求和）+ 日志 chunk（压缩体 LENGTH 求和）。
        sqlx::query(
            "INSERT INTO artifacts (build_id, name, path, size, sha256, created_at, retention_until)
             VALUES (?, 'a.bin', '1/a.bin', 100, 'x', 0, 1)",
        )
        .bind(b1)
        .execute(&pool)
        .await
        .expect("产物");
        sqlx::query(
            "INSERT INTO artifacts (build_id, name, path, size, sha256, created_at, retention_until)
             VALUES (?, 'b.bin', '1/b.bin', 250, 'y', 0, 1)",
        )
        .bind(b1)
        .execute(&pool)
        .await
        .expect("产物");
        let job_id = insert_job(&pool, b1, "compile", "succeeded", None).await;
        sqlx::query(
            "INSERT INTO logs (build_id, job_id, attempt, start_seq, end_seq, step, stream, data, created_at)
             VALUES (?, ?, 1, 0, 0, -1, '', X'1f8b', 0)",
        )
        .bind(b1)
        .bind(job_id)
        .execute(&pool)
        .await
        .expect("日志");

        let snap = snapshot(&pool).await;
        assert_eq!(snap.builds_terminal.get("succeeded"), Some(&2));
        assert_eq!(snap.builds_terminal.get("failed"), Some(&1));
        assert_eq!(snap.builds_today.get("succeeded"), Some(&1));
        assert_eq!(snap.builds_today.get("failed"), Some(&1));
        assert_eq!(snap.artifact_bytes, 350, "产物 size 求和");
        assert_eq!(snap.log_bytes, 2, "gzip 魔数 X'1f8b' = 2 字节");
    }

    /// 最近构建：跨项目倒序 + 可见性过滤 + limit。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recent_builds_lists_by_activity_desc() {
        let (_dir, pool) = fixture().await;
        ProjectRepo::new(pool.clone())
            .create(NewProject {
                name: "other".into(),
                scm_type: ScmType::Git,
                scm_url: "https://example.com/other".into(),
                default_branch: None,
            })
            .await
            .expect("建 other");
        let projects = ProjectRepo::new(pool.clone()).list().await.expect("清单");
        let demo = projects.iter().find(|p| p.name == "demo").expect("demo");
        let other = projects.iter().find(|p| p.name == "other").expect("other");

        // demo 两条：d1 终态（finished 2000）、d2 运行中（updated 1002）。
        // other 一条：o1 终态（finished 3000，最晚）。
        let d1 = insert_build(&pool, demo.id, "release", 1).await;
        let d2 = insert_build(&pool, demo.id, "release", 2).await;
        let o1 = insert_build(&pool, other.id, "build", 1).await;
        set_build_status(&pool, d1, "succeeded").await;
        set_build_status_at(&pool, o1, "succeeded", 3_000).await;

        // 只给 demo 可见（其他项目不可见）。
        let visible = vec![demo.clone()];
        let recent = recent_builds(&pool, &visible, 10).await.expect("最近");
        assert_eq!(recent.len(), 2, "只列可见项目构建");
        assert_eq!(recent[0].number, 1, "d1 终态（2000）先于运行中 d2（1002）");
        assert_eq!(recent[1].number, 2);
        assert_eq!(recent[0].status, "succeeded");

        // 全量可见：o1 终态（3000）最晚 → 排最前。
        let visible = vec![demo.clone(), other.clone()];
        let recent = recent_builds(&pool, &visible, 10).await.expect("最近");
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].project, "other", "o1 终态最晚排最前");

        // limit 生效。
        let recent = recent_builds(&pool, &visible, 1).await.expect("最近");
        assert_eq!(recent.len(), 1);
        let _ = d2;
    }

    // -----------------------------------------------------------------------
    // 测试夹具
    // -----------------------------------------------------------------------

    /// 直插构建行（queued），返回 id。
    async fn insert_build(pool: &SqlitePool, project_id: i64, pipeline: &str, number: i64) -> i64 {
        sqlx::query(
            "INSERT INTO builds (project_id, pipeline_name, number, status, trigger, trigger_detail, attempt, snapshot, updated_at)
             VALUES (?, ?, ?, 'queued', 'manual', '{}', 1, '{}', ?)",
        )
        .bind(project_id)
        .bind(pipeline)
        .bind(number)
        .bind(1_000 + number)
        .execute(pool)
        .await
        .expect("建构建")
        .last_insert_rowid()
    }

    async fn set_build_status(pool: &SqlitePool, id: i64, status: &str) {
        set_build_status_at(pool, id, status, 2_000).await
    }

    async fn set_build_status_at(pool: &SqlitePool, id: i64, status: &str, at: i64) {
        sqlx::query("UPDATE builds SET status = ?, finished_at = ?, updated_at = ? WHERE id = ?")
            .bind(status)
            .bind(at)
            .bind(at)
            .bind(id)
            .execute(pool)
            .await
            .expect("置状态");
    }

    async fn insert_job(
        pool: &SqlitePool,
        build_id: i64,
        name: &str,
        status: &str,
        waiting: Option<&str>,
    ) -> i64 {
        sqlx::query(
            "INSERT INTO jobs (build_id, stage_index, name, status, attempt, labels, timeout_minutes, retry_count, allow_failure, waiting_detail)
             VALUES (?, 0, ?, ?, 1, '[]', 0, 0, 0, ?)",
        )
        .bind(build_id)
        .bind(name)
        .bind(status)
        .bind(waiting)
        .execute(pool)
        .await
        .expect("建任务")
        .last_insert_rowid()
    }
}
