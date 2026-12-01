#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo"
: "${CVBBMSO_SERVER_ORIGIN:?Set the deployed monitoring HTTPS origin.}"
python3 - <<'PY'
import os
import urllib.parse
origin = urllib.parse.urlsplit(os.environ['CVBBMSO_SERVER_ORIGIN'])
if origin.scheme != 'https' or not origin.hostname or not origin.hostname.isascii() or origin.username or origin.password or origin.path not in ('', '/') or origin.query or origin.fragment or not 1 <= (443 if origin.port is None else origin.port) <= 65535:
    raise SystemExit('CVBBMSO_SERVER_ORIGIN must be an HTTPS origin without credentials, path, query or fragment.')
PY
target=$(rustc -vV | sed -n 's/^host: //p')
case "$target" in
    x86_64-unknown-linux-gnu) architecture=x86_64 ;;
    aarch64-unknown-linux-gnu) architecture=aarch64 ;;
    *) printf 'Unsupported native build target: %s\n' "$target" >&2; exit 1 ;;
esac
version=$(python3 - <<'PY'
import pathlib, tomllib
print(tomllib.loads(pathlib.Path('Cargo.toml').read_text())['workspace']['package']['version'])
PY
)
revision=${CVBBMSO_SOURCE_REVISION:-}
if [[ -z "$revision" ]]; then revision=$(git rev-parse HEAD); fi
[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || { printf '%s\n' 'Provide the full source commit in CVBBMSO_SOURCE_REVISION.' >&2; exit 1; }
export CVBBMSO_SOURCE_REVISION="$revision"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-0}

cargo build --release --locked --target "$target" -p cvbbmso-client -p cvbbmso-network --bin cvbbmso-client --bin cvbbmso-egress
strip --strip-unneeded "target/$target/release/cvbbmso-client" "target/$target/release/cvbbmso-egress"
python3 scripts/linux/prepare-package.py "$target"
(
    cd crates/cvbbmso-client
    npm exec --yes --package @tauri-apps/cli@2.12.5 -- tauri bundle --ci --no-binary-patching --bundles deb,rpm --target "$target"
)
output="$repo/target/linux-candidate/$architecture"
mkdir -p "$output"
for format in deb rpm; do
    case "$format" in
        deb) pattern="*_${version}_*.deb" ;;
        rpm) pattern="*-${version}-*.rpm" ;;
    esac
    mapfile -t packages < <(find "target/$target/release/bundle/$format" -maxdepth 1 -type f -name "$pattern")
    [[ ${#packages[@]} = 1 ]] || { printf 'Expected one %s package.\n' "$format" >&2; exit 1; }
    cp -- "${packages[0]}" "$output/CVBBMSO-${version}-${architecture}.$format"
done
python3 scripts/linux/verify-rpm.py "$output/CVBBMSO-${version}-${architecture}.rpm"
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    -C target/linux-package -czf "$output/CVBBMSO-${version}-${architecture}.tar.gz" \
    payload install.sh uninstall.sh install-common.sh README.md
python3 - "$output" "$target" "$version" "$architecture" <<'PY'
import hashlib, json, os, pathlib, sys
output = pathlib.Path(sys.argv[1])
artifacts = [output / f'CVBBMSO-{sys.argv[3]}-{sys.argv[4]}{suffix}' for suffix in ('.rpm', '.deb', '.tar.gz')]
digests = {}
for path in artifacts:
    digest = hashlib.file_digest(path.open('rb'), 'sha256').hexdigest()
    path.with_name(path.name + '.sha256').write_text(f'{digest}  {path.name}\n')
    digests[path.name] = digest
(output / 'candidate.json').write_text(json.dumps({'version': sys.argv[3], 'target': sys.argv[2], 'commit': os.environ['CVBBMSO_SOURCE_REVISION'], 'monitor_origin': os.environ['CVBBMSO_SERVER_ORIGIN'], 'signature_status': 'unsigned', 'files': digests}, indent=2) + '\n')
PY
printf 'Unsigned Linux candidate packages: %s\n' "$output"
