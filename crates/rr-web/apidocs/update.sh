#!/bin/sh
# Copies Swagger UI from the npm package into vendor/, which is built into
# the binary (the OpenAPI listener serves it; nothing is loaded from the
# internet at run time).
#   crates/rr-web/apidocs/update.sh          after changing package.json
#   crates/rr-web/apidocs/update.sh --check  CI: vendor/ matches package-lock.json
# Install scripts stay off: swagger-ui-dist pulls in @scarf/scarf, which
# would report the installation.
set -eu
cd "$(dirname "$0")"
export SCARF_ANALYTICS=false
npm ci --ignore-scripts --no-audit --no-fund >/dev/null
FILES="swagger-ui-bundle.js swagger-ui-bundle.js.LICENSE.txt swagger-ui.css LICENSE NOTICE"
version=$(node -p 'require("./node_modules/swagger-ui-dist/package.json").version')
if [ "${1:-}" = --check ]; then
    for f in $FILES; do
        if ! cmp -s "node_modules/swagger-ui-dist/$f" "vendor/$f"; then
            echo "vendor/$f does not match swagger-ui-dist $version: run crates/rr-web/apidocs/update.sh and commit vendor/" >&2
            exit 1
        fi
    done
    grep -qx "$version" vendor/VERSION || { echo "vendor/VERSION is not $version: run crates/rr-web/apidocs/update.sh" >&2; exit 1; }
    echo "vendor/ matches swagger-ui-dist $version"
    exit 0
fi
mkdir -p vendor
for f in $FILES; do cp "node_modules/swagger-ui-dist/$f" "vendor/$f"; done
echo "$version" > vendor/VERSION
echo "vendor/ now holds swagger-ui-dist $version"
