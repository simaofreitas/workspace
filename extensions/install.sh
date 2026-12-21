#!/bin/sh
# Installs the Workbench extension in Super for every project. Run it again after changing the source.
# It copies because Super doesn't load linked extensions, and shows one kept in a repo only in that repo.
set -eu
src="$(cd "$(dirname "$0")" && pwd)/workbench"
dest="$HOME/.super.engineering/extensions/workbench"
mkdir -p "$dest"
rsync -a --delete --exclude /.media/ "$src/" "$dest/"
echo "Installed in $dest"
