#!/bin/sh
# Type-checks Workbench against the pipeline's own web app as the build reads it: product-pipeline's origin/main
# (PIPELINE_REF) from the repository beside this one (PIPELINE_REPO), or a checkout's files with PIPELINE.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
if [ -z "${PIPELINE:-}" ]; then
  repo="${PIPELINE_REPO:-$here/../../../product-pipeline}"
  git -C "$repo" fetch -q origin
  PIPELINE="$work/pipeline"
  mkdir -p "$PIPELINE"
  git -C "$repo" archive "${PIPELINE_REF:-origin/main}" web/src src/product_pipeline/templates | tar -x -C "$PIPELINE"
fi
# The console's files name their packages, which resolve to this package's copies, as in the build.
cat > "$work/tsconfig.json" <<JSON
{
  "extends": "$here/tsconfig.json",
  "compilerOptions": {
    "baseUrl": "$here",
    "typeRoots": ["$here/node_modules/@types"],
    "paths": {
      "@pipeline/*": ["$PIPELINE/web/src/*"],
      "@tokens": ["src/vite-env.d.ts"],
      "react": ["node_modules/@types/react"],
      "react/*": ["node_modules/@types/react/*"],
      "react-dom": ["node_modules/@types/react-dom"],
      "react-dom/*": ["node_modules/@types/react-dom/*"],
      "*": ["node_modules/*"]
    }
  },
  "include": ["$here/src/**/*.ts", "$here/src/**/*.tsx"]
}
JSON
cd "$here"
npx tsc -p "$work/tsconfig.json"
