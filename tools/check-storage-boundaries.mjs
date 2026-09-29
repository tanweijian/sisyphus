// ADR-0032: check package dependencies and production source boundaries.
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { productionSource } from './rust-production-source.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: root, encoding: 'utf8' }));
const packages = new Map(metadata.packages.map(p => [p.name, p]));
const errors = [];
function requireDependencies(name, allowed) {
  for (const dependency of packages.get(name).dependencies) {
    if (!allowed.includes(dependency.name)) errors.push(`${name}: forbidden dependency ${dependency.name}`);
  }
}
requireDependencies('sisyphus-storage', ['tokio', 'tracing', 'serde', 'serde_json', 'sqlx', 'futures', 'sha2', 'chrono', 'reqwest', 'tempfile']);
for (const dependency of packages.get('sisyphus-persistence').dependencies) {
  if (['sisyphus-proto', 'sisyphus-server', 'argon2', 'chacha20poly1305'].includes(dependency.name)) errors.push(`sisyphus-persistence: forbidden dependency ${dependency.name}`);
}
for (const dependency of packages.get('sisyphus-server').dependencies) {
  if (dependency.name === 'sqlx' && dependency.kind !== 'dev') errors.push('sisyphus-server: sqlx must be a dev dependency');
}
// Agent's workspace dependency closure must stop at the shared protocol.
function checkAgent(name, seen = new Set()) {
  if (seen.has(name)) return;
  seen.add(name);
  if (['sisyphus-storage', 'sisyphus-persistence', 'sisyphus-server', 'sisyphus-model'].includes(name)) errors.push(`Agent dependency closure contains ${name}`);
  for (const dependency of packages.get(name)?.dependencies ?? []) {
    if (dependency.kind !== 'dev' && packages.has(dependency.name)) checkAgent(dependency.name, seen);
  }
}
checkAgent('sisyphus-agent');
function visit(directory, check) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) visit(path, check);
    else if (path.endsWith('.rs')) check(path, readFileSync(path, 'utf8'));
  }
}
visit(join(root, 'sisyphus-storage/src'), (path, text) => {
  if (/sisyphus_(?:model|proto|persistence|server)|utoipa|StoreBundle|PgStore|\b(?:Artifact|Build|Job|Agent|User|Pipeline|LogArchive|S3BackendIdentity)\b/.test(text)) errors.push(`${relative(root, path)}: business code in infrastructure`);
});
visit(join(root, 'sisyphus-server/src'), (path, text) => {
  // Server's unit-test modules may use driver-backed fixtures; production cannot.
  const production = productionSource(text);
  if (/\b(?:SqlitePool|PgPool|StoreBundle|PgStore)\b|\bsqlx\s*::|sqlite_pool_compat|from_legacy|into_legacy/.test(production)) errors.push(`${relative(root, path)}: driver or transitional composition in production`);
  if (path === join(root, 'sisyphus-server/src/lib.rs') && /pub\s+mod\s+(?:store|storage|logs|secrets)\b/.test(production)) errors.push(`${relative(root, path)}: removed compatibility module`);
});
if (errors.length) {
  console.error(errors.join('\n'));
  process.exitCode = 1;
} else console.log('ADR-0032 storage, persistence, Server and Agent boundaries passed.');
