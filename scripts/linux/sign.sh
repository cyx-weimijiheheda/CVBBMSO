#!/usr/bin/env bash
set -euo pipefail
[[ $# = 2 ]] || { printf 'Usage: %s OUTPUT_DIRECTORY FULL_GPG_FINGERPRINT\n' "$0" >&2; exit 1; }
output=$(cd -- "$1" && pwd)
key=${2^^}
[[ "$key" =~ ^([0-9A-F]{40}|[0-9A-F]{64})$ ]] || { printf '%s\n' 'Use a full OpenPGP fingerprint.' >&2; exit 1; }
[[ -z "$(find "$output" -type l -print -quit)" ]] || { printf '%s\n' 'The artifact tree must not contain symlinks.' >&2; exit 1; }
for command in gpg rpmsign rpmkeys rpm python3; do command -v "$command" >/dev/null; done
gpg --batch --list-secret-keys "$key" >/dev/null 2>&1 || { printf '%s\n' 'The selected private signing key is unavailable.' >&2; exit 1; }
mapfile -d '' packages < <(find "$output" -type f \( -name '*.rpm' -o -name '*.deb' -o -name '*.tar.gz' \) -print0 | sort -z)
[[ ${#packages[@]} -gt 0 ]] || { printf '%s\n' 'No packages found.' >&2; exit 1; }
temporary=$(mktemp -d "$output/.signature-check.XXXXXXXX")
trap 'rm -rf -- "$temporary"' EXIT
gpg --armor --export "$key" >"$output/release-key.asc"
[[ -s "$output/release-key.asc" ]]
rpm --dbpath "$temporary/rpmdb" --initdb
rpmkeys --dbpath "$temporary/rpmdb" --import "$output/release-key.asc"
for package in "${packages[@]}"; do
    if [[ "$package" = *.rpm ]]; then
        rpmsign --define "_gpg_name $key" --define '_gpg_digest_algo sha256' --addsign "$package"
        rpmkeys --dbpath "$temporary/rpmdb" --checksig "$package"
    fi
    gpg --batch --yes --armor --local-user "$key" --output "$package.asc" --detach-sign "$package"
    gpg --verify "$package.asc" "$package"
done
python3 - "$output" "$key" <<'PY'
import hashlib, json, pathlib, sys
output = pathlib.Path(sys.argv[1])
for metadata in output.rglob('candidate.json'):
    data = json.loads(metadata.read_text())
    for name in data['files']:
        if pathlib.Path(name).name != name:
            raise SystemExit('Invalid artifact name in candidate metadata.')
        artifact = metadata.parent / name
        digest = hashlib.file_digest(artifact.open('rb'), 'sha256').hexdigest()
        data['files'][name] = digest
        artifact.with_name(name + '.sha256').write_text(f'{digest}  {name}\n')
    data.update(signature_status='gpg', signing_fingerprint=sys.argv[2])
    metadata.write_text(json.dumps(data, indent=2) + '\n')
paths = sorted(path for path in output.rglob('*') if path.is_file() and not any(part.startswith('.signature-check.') for part in path.parts) and path.name not in ('SHA256SUMS', 'SHA256SUMS.asc'))
with (output / 'SHA256SUMS').open('w') as manifest:
    for path in paths:
        manifest.write(f'{hashlib.file_digest(path.open("rb"), "sha256").hexdigest()}  {path.relative_to(output)}\n')
PY
gpg --batch --yes --armor --local-user "$key" --output "$output/SHA256SUMS.asc" --detach-sign "$output/SHA256SUMS"
gpg --verify "$output/SHA256SUMS.asc" "$output/SHA256SUMS"
printf 'Signed artifacts with OpenPGP fingerprint %s\n' "$key"
