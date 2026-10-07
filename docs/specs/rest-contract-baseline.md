# SQLite/PostgreSQL REST contract suite

Issue #190 established `sisyphus-server/tests/rest_contract.rs` as the shared
HTTP contract entry point; #193–#199 migrated the vertical capabilities, and
#189 completed the application workflows and recovery coverage. Both backend
composition roots use `api::router`, driven with `tower::ServiceExt::oneshot`.
Assertions observe requests, response bodies, streams and audit APIs. Historical
scheduler data and object loss are fixture arrangements because they have no
HTTP write API; assertions do not inspect private repositories.

## Coverage

| Area | Shared observable scenarios |
| --- | --- |
| Platform | Health JSON, API 404, metrics authentication, Swagger/OpenAPI in debug with `dev-docs`, static overrides and SPA fallback, including before database selection |
| Setup and identity | Token verification, database verification failure and retry, concurrent first-admin creation, initialization cannot reopen, login/session/PAT, disabled accounts and concurrent last-admin protection |
| Security | Authentication before cookie CSRF for each route group, PAT CSRF exemption, Agent/user token isolation, project permissions and secret-free audit side effects |
| Project management | Metadata, members, favorites, secrets, SCM credentials/probes, validation/conflict/not-found and asynchronous deletion visibility |
| Execution (`rest_contract/execution.rs`) | Definitions/revisions, concurrent first save, builds and snapshots, cancellation/reruns, trigger validation and poll history, overview and metrics |
| Transfer (`rest_contract/transfer.rs`) | Agent-bound file upload/download, unavailable bodies and re-upload recovery, read-only consistency diagnosis, incomplete sets remain hidden, manifest validation, concurrent/idempotent set publication, pending log archives and failed-body retry, terminal SSE and deletion |

OpenAPI snapshot, web API inventory/mock checks and existing gRPC/Agent
integration tests remain separate regression gates. Existing S3 object and
archive tests retain multipart, checksum, publication and retention coverage.
See [ADR-0034](../adr/0034-server-application-seams.md) for responsibility and
dependency boundaries.

## Running the suite

实例设置切片（#210）由 `rest_contract/instance_settings.rs` 在两种后端执行同一契约：全局管理员读取和保存两个布尔开关、cookie CSRF/PAT/Setup/Agent token 隔离、非法更新不改变保存值与审计、刷新后的差异、重新装配后注册和 `/metrics` 的实际行为。`GET/PUT /api/v1/config/instance` 同时加入 OpenAPI 与 Web/MSW 共享清单；管理入口为 `/admin/settings`。

产物传输设置切片（#216）增加 `GET/PUT /api/v1/config/artifact-transfer`。`rest_contract/artifact_transfer_settings.rs` 在 SQLite 与真实 PostgreSQL 执行同一管理及实际上传契约：整组校验、独立保存、审计原子回滚、权限与 cookie CSRF/PAT 隔离、启动快照及重启后的单文件/任务配额。`s3_artifacts` 经真实 HTTP 传输观察重启前单 PUT/CopyObject 和重启后 multipart 上传/复制的分片及 Range，Web/MSW 和 OpenAPI 同步。

SMTP 切片（#213）由 `rest_contract/smtp.rs` 复用双后端 Router 契约：SMTP 字段归入 `instance_settings`，正常迁移移除独立表，不导入历史配置。保留 `GET/PUT /api/v1/config/smtp` 的脱敏读取及立即生效语义；密码省略或 null 保留、非空替换、空串清除。凭据保留在行锁内解析，SMTP 与其成功审计同事务提交，注册/metrics 的保存值、当前快照和待重启状态不受影响。真实回环 SMTP 服务通过生产通知订阅和发送器验证连续保存后的发件地址、认证密码保留/替换/清除，以及更新其它设置组不会恢复旧 SMTP；OpenAPI、Web 管理表单、MSW、客户端类型及中英文文案同步。

The PostgreSQL case is ignored by default and requires a fresh disposable
database owned by a non-superuser. Configure `SISYPHUS_TEST_POSTGRES_HOST`,
`SISYPHUS_TEST_POSTGRES_PORT`, `SISYPHUS_TEST_POSTGRES_DATABASE`,
`SISYPHUS_TEST_POSTGRES_USERNAME`, `SISYPHUS_TEST_POSTGRES_PASSWORD`, and
optionally `SISYPHUS_TEST_POSTGRES_TLS` (default `disable`). Then run:

```sh
cargo test -p sisyphus-server --test rest_contract -- --include-ignored
```

Without PostgreSQL settings, run the default suite with no `--include-ignored`.
The CI PostgreSQL 14/18 matrix provisions a dedicated database and explicitly
runs the PostgreSQL case. Reusing an initialized database is invalid: Setup
and resource names assume a fresh installation for each run.

Both adapters share the process-level Prometheus recorder when run in one test
binary. The two full suites serialize their metric scenarios and assert
counter increments relative to their initial HTTP sample, preserving the
idempotent cancellation check when both backends run together.

## Compatibility

There are no accepted backend exceptions in the completed Router suite.
The temporary #190 difference (`GET /healthz` returning PostgreSQL 204) was
removed by #199. SQLite, PostgreSQL and the unselected Setup state now return
the existing OpenAPI contract: `200 {"status":"ok"}`.
