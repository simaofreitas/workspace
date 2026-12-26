#!/bin/sh
# Builds Workbench (new) from the pipeline's own Today components and installs it in Super for every project.
# It builds from the pipeline's origin/main (PIPELINE_REF), read from the product-pipeline repository beside this one
# (PIPELINE_REPO) without touching that checkout. PIPELINE builds from a checkout's files as they are instead.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
dest="$HOME/.super.engineering/extensions/workbench-next"
if [ -z "${PIPELINE:-}" ]; then
  repo="${PIPELINE_REPO:-$here/../../../product-pipeline}"
  ref="${PIPELINE_REF:-origin/main}"
  git -C "$repo" fetch -q origin
  PIPELINE="$(mktemp -d)"
  trap 'rm -rf "$PIPELINE"' EXIT
  git -C "$repo" archive "$ref" web/src src/product_pipeline/templates/console/tokens.css | tar -x -C "$PIPELINE"
  echo "Building from product-pipeline $(git -C "$repo" rev-parse --short "$ref")"
fi
export PIPELINE
cd "$here"
[ -d node_modules ] || pnpm install --frozen-lockfile
pnpm -s build
mkdir -p "$dest"
rsync -a --delete "$here/dist/" "$dest/"
echo "Installed in $dest"
