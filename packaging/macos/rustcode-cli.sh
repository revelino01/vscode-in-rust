#!/usr/bin/env bash
# `rustcode` command-line launcher shipped inside RustCode.app (Contents/Resources/bin/rustcode).
# Symlink it onto PATH, e.g.: ln -s "/Applications/RustCode.app/Contents/Resources/bin/rustcode" /usr/local/bin/rustcode
set -euo pipefail
SOURCE="${BASH_SOURCE[0]}"
while [ -L "${SOURCE}" ]; do
    DIR="$(cd -P "$(dirname "${SOURCE}")" && pwd)"
    SOURCE="$(readlink "${SOURCE}")"
    [[ "${SOURCE}" != /* ]] && SOURCE="${DIR}/${SOURCE}"
done
CONTENTS="$(cd -P "$(dirname "${SOURCE}")/../.." && pwd)"
exec "${CONTENTS}/MacOS/rustcode" "$@"
