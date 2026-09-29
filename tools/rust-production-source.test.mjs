import assert from 'node:assert/strict';
import { test } from 'node:test';
import { productionSource } from './rust-production-source.mjs';

test('test fixtures cannot hide a later forbidden production import', () => {
  const result = productionSource(`
    #[cfg(test)] #[path = "fixture.rs"] pub(crate) mod fixture;
    #[cfg(test)] mod tests { fn fixture() { let _ = "}"; /* } */ } }
    use sqlx::SqlitePool;
  `);
  assert.match(result, /use sqlx::SqlitePool/);
  assert.doesNotMatch(result, /mod fixture|mod tests/);
});

test('comments and string literals do not look like driver imports', () => {
  const result = productionSource(`
    // sqlx::PgPool
    /* outer /* sqlx::SqlitePool */ nested */
    const HELP: &str = r##"sqlx::PgPool { }"##;
    const OTHER: &str = "sqlx::SqlitePool";
    fn business<'a>() { let brace = '}'; }
  `);
  assert.doesNotMatch(result, /sqlx::/);
  assert.match(result, /fn business<'a>/);
});
