#!/usr/bin/env bash
# Coordinator-only UI verification: token contract + tsc + vite build, in a
# private build dir so concurrent tsc runs cannot corrupt tsconfig tsbuildinfo.
set -euo pipefail
cd "$(dirname "$0")/../ui"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
echo "== check:tokens =="
node scripts/check-colors.mjs
echo "== tsc =="
npx tsc -p tsconfig.json --noEmit --tsBuildInfoFile "$out/app.tsbuildinfo" --composite false --incremental false
echo "== vite build =="
npx vite build --logLevel warn
echo "OK"
