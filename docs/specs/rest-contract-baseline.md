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
