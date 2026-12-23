#!/usr/bin/env bash
# Compile the TypeScript client to plain ES modules for the web UI.
set -euo pipefail
cd "$(dirname "$0")/.."
TSC=${TSC:-$(ls ~/.nvm/versions/node/*/lib/node_modules/vercel/node_modules/typescript/bin/tsc 2>/dev/null | head -1 || true)}
if [ -z "$TSC" ]; then TSC=$(command -v tsc || true); fi
[ -n "$TSC" ] || { echo "tsc not found; install typescript or set TSC=/path/to/tsc" >&2; exit 1; }
mkdir -p web/vendor
node "$TSC" --outDir web/vendor --module es2020 --target es2020 --moduleResolution bundler \
  --declaration false --rewriteRelativeImportExtensions --noEmit false --skipLibCheck --strict \
  --lib es2020,dom clients/js/src/index.ts clients/js/src/query.ts
cat > web/vendor/mmdb-client.js <<'JS'
// Entry point for the web UI: the compiled @mmdb/client.
export * from "./index.js";
JS
echo "built web/vendor: $(ls web/vendor | tr '\n' ' ')"
