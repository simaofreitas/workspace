#!/bin/sh
# Builds Workbench (new) from the pipeline's own Today components and installs it in Super for every project.
# PIPELINE names the product-pipeline checkout to build from; it defaults to the one beside this repository.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
dest="$HOME/.super.engineering/extensions/workbench-next"
cd "$here"
[ -d node_modules ] || pnpm install --frozen-lockfile
pnpm -s build
mkdir -p "$dest"
rsync -a --delete "$here/dist/" "$dest/"
echo "Installed in $dest"
