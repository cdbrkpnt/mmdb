#!/usr/bin/env bash
# Build the documentation site and push it to the public cdbrkpnt/mmdb-docs
# repository, which GitHub Pages serves at https://cdbrkpnt.github.io/mmdb-docs/.
# Needs push access to that repository (SSH key or a token via git credentials).
set -euo pipefail
cd "$(dirname "$0")/.."
node scripts/build-docs.mjs
SITE=$(mktemp -d)
cp -r web/docs/. "$SITE"/
cp docs/comparison.html "$SITE"/comparison.html
touch "$SITE"/.nojekyll
cd "$SITE"
git init -q -b main
git add -A
git -c user.name="${GIT_AUTHOR_NAME:-mmdb}" -c user.email="${GIT_AUTHOR_EMAIL:-mmdb@localhost}" commit -q -m "Publish documentation site"
git push -f "${MMDB_DOCS_REMOTE:-git@github.com:cdbrkpnt/mmdb-docs.git}" main
cd / && rm -rf "$SITE"
echo "published"
