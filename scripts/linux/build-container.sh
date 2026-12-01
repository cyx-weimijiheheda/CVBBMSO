#!/usr/bin/env bash
set -euo pipefail
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo"
: "${CVBBMSO_SERVER_ORIGIN:?Set the deployed monitoring HTTPS origin.}"
[[ -z "$(git status --porcelain --untracked-files=all)" ]] || { printf '%s\n' 'Build delivery packages from a clean commit.' >&2; exit 1; }
revision=$(git rev-parse HEAD)
epoch=$(git show -s --format=%ct HEAD)
selection=${1:-all}
case "$selection" in all) architectures=(x86_64 aarch64) ;; x86_64|aarch64) architectures=("$selection") ;; *) printf 'Usage: %s [all|x86_64|aarch64]\n' "$0" >&2; exit 1 ;; esac
container=
trap 'if [[ -n "$container" ]]; then podman rm -f "$container" >/dev/null; fi' EXIT
for architecture in "${architectures[@]}"; do
    case "$architecture" in x86_64) platform=linux/amd64 ;; aarch64) platform=linux/arm64 ;; esac
    image="localhost/cvbbmso-linux-build-${architecture}:1.99.1"
    podman build --platform "$platform" -t "$image" -f scripts/linux/Containerfile .
    container=$(podman create --platform "$platform" "$image" sleep infinity)
    podman start "$container" >/dev/null
    # Streaming the snapshot also works with a remote Podman engine, whose
    # filesystem may not expose the desktop application's workspace path.
    tar --exclude=./target --exclude=./.git -cf - . | podman exec -i "$container" tar -C /workspace -xf -
    podman exec -e "CVBBMSO_SERVER_ORIGIN=$CVBBMSO_SERVER_ORIGIN" -e "CVBBMSO_SOURCE_REVISION=$revision" -e "SOURCE_DATE_EPOCH=$epoch" "$container" bash scripts/linux/build.sh
    output="$repo/target/linux-candidate/$architecture"
    mkdir -p "$output"
    podman cp "$container:/workspace/target/linux-candidate/$architecture/." "$output/"
    podman rm -f "$container" >/dev/null
    container=
done
