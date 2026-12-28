#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --workspace --release --locked
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
cargo generate-rpm -o "$out/"
packages=("$out"/*.rpm)
[[ ${#packages[@]} == 1 && -f "${packages[0]}" ]]
rpm=${packages[0]}
id=com.chrisdaggas.datacleaner
(
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    rpm2cpio "$rpm" | (cd "$stage" && cpio -idm --quiet './usr/share/applications/*' './usr/share/metainfo/*' './usr/share/icons/hicolor/*')
    desktop="$stage/usr/share/applications/$id.desktop"
    desktop-file-validate "$desktop"
    test -s "$stage/usr/share/metainfo/$id.metainfo.xml"
    icon=$(sed -n 's/^Icon=//p' "$desktop" | head -1)
    [[ -n "$icon" && "$icon" != */* ]]
    compgen -G "$stage/usr/share/icons/hicolor/*/apps/$icon.*" >/dev/null
    appstreamcli validate-tree --no-net "$stage"
    provides=$(rpm -qp --provides "$rpm")
    for capability in "application($id.desktop)" "metainfo($id.metainfo.xml)"; do
        grep -Fx -- "$capability" <<< "$provides" || { echo "Missing $capability" >&2; exit 1; }
    done
)
mkdir -p dist/rpm
install -m644 "$rpm" dist/rpm/
echo "Built $PWD/dist/rpm/$(basename "$rpm")"
