# SQLite/PostgreSQL REST contract baseline

Issue #190 establishes `sisyphus-server/tests/rest_contract.rs` as the shared
HTTP contract entry point. Each backend is assembled as its complete Router
and driven with `tower::ServiceExt::oneshot`; the suite does not call handlers
directly, open a listening socket, or inspect backend-specific repository
types.

The common scenarios cover:

- public liveness and setup-status endpoints;
- setup-token verification and first-admin initialization;
- invalid login and successful session authentication;
- a protected endpoint without credentials and with a session;
- Agent registration input validation; and
- the unified API 404 error body.

The PostgreSQL case is an ignored integration test unless a disposable test
database is configured with `SISYPHUS_TEST_POSTGRES_HOST`, `PORT`, `DATABASE`,
`USERNAME`, and `PASSWORD` (optional `TLS`, defaulting to `disable`). This is
the same opt-in convention used by the existing PostgreSQL integration tests;
the PostgreSQL 14/18 CI matrix creates a dedicated database and runs it.

## Explicit compatibility exception

The baseline currently records one existing difference rather than masking it:

| Request | SQLite | PostgreSQL | Reason kept for now |
| --- | --- | --- | --- |
| `GET /healthz` | `200 {"status":"ok"}` | `204 No Content` | The PostgreSQL runtime predates the JSON health response. #190 is a behavior baseline and does not change production behavior. |

Any additional backend difference must either make the shared scenario fail or
be added here and to the `CONTRACT_EXCEPTIONS` list in the test with a concrete
reason and follow-up seam. The list is intentionally small and reviewable.
