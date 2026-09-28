#!/usr/bin/env bash
set -euo pipefail

case "${1:-}" in
  server)
    features="$(cargo tree -p sisyphus-server -e features)"
    grep -q 'sqlx feature "sqlite"' <<<"$features"
    grep -q 'sqlx feature "postgres"' <<<"$features"
    ;;
  agent)
    if cargo tree -p sisyphus-agent -e normal | grep -Eq '(^| )sqlx v|(^| )rusqlite v'; then
      echo "database driver leaked into sisyphus-agent" >&2
      exit 1
    fi
    ;;
  *)
    echo "usage: $0 {server|agent}" >&2
    exit 2
    ;;
esac
