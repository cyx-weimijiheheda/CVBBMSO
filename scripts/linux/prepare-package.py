#!/usr/bin/env python3
"""Stage a single Linux architecture and generate package-manager hooks."""

import pathlib
import re
import shutil
import json
import subprocess
import sys

repo = pathlib.Path(__file__).resolve().parents[2]
target = sys.argv[1]
stage = repo / "target" / "linux-package"
payload = stage / "payload"
release = repo / "target" / target / "release"
if stage.exists():
    shutil.rmtree(stage)
payload.mkdir(parents=True)

# Keep the declared package floor honest when a developer uses a newer host.
for binary in ("cvbbmso-client", "cvbbmso-egress"):
    versions = subprocess.check_output(["readelf", "--version-info", release / binary], text=True)
    required = [tuple(map(int, value.split("."))) for value in re.findall(r"GLIBC_([0-9.]+)", versions)]
    if not required or max(required) > (2, 39):
        raise SystemExit("Build on the pinned glibc 2.39 baseline; the binary exceeds the package ABI floor.")

# Include the resolved build graph and upstream license/notice files. These
# records also cover build dependencies; they do not assert static linkage.
metadata = json.loads(subprocess.check_output([
    "cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
], cwd=repo))
notices = ["CVBBMSO third-party build dependency notices\n"]
for package in sorted(metadata["packages"], key=lambda item: (item["name"], item["version"])):
    if package["source"] is None:
        continue
    root = pathlib.Path(package["manifest_path"]).parent
    notices.append(f"\n{package['name']} {package['version']}\nLicense: {package['license'] or 'See upstream license file'}\nSource: {package['repository'] or package['source']}\n")
    candidates = [path for path in root.iterdir() if path.is_file() and path.name.lower().startswith(("license", "copying", "notice"))]
    if package["license_file"]:
        candidates.append(root / package["license_file"])
    if package["name"] == "openh264-sys2":
        candidates.append(root / "upstream/LICENSE")
    for path in sorted(set(candidates)):
        notices.append(f"\n--- {path.relative_to(root)} ---\n{path.read_text(errors='replace')}\n")
notice_file = payload / "usr/share/doc/cvbbmso/THIRD_PARTY_NOTICES.txt"
notice_file.parent.mkdir(parents=True)
notice_file.write_text("".join(notices))

files = {
    "usr/bin/cvbbmso-client": release / "cvbbmso-client",
    "usr/libexec/cvbbmso-egress": release / "cvbbmso-egress",
    "usr/share/applications/edu.buaa.accoding.cvbbmso.desktop": repo / "deploy/linux/cvbbmso.desktop",
    "usr/share/icons/hicolor/128x128/apps/edu.buaa.accoding.cvbbmso.png": repo / "crates/cvbbmso-client/icons/icon.png",
    "usr/share/polkit-1/actions/edu.buaa.accoding.cvbbmso.egress.policy": repo / "deploy/linux/edu.buaa.accoding.cvbbmso.egress.policy",
    "usr/lib/systemd/system/cvbbmso-egress-recover.service": repo / "deploy/linux/cvbbmso-egress-recover.service",
    "usr/lib/systemd/system/cvbbmso-egress-recover.timer": repo / "deploy/linux/cvbbmso-egress-recover.timer",
}
for relative, source in files.items():
    destination = payload / relative
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(0o755 if relative.startswith(("usr/bin/", "usr/libexec/")) else 0o644)

origin = payload / "usr/share/cvbbmso/install-origin"
origin.parent.mkdir(parents=True)
origin.write_text("tar\n")
for kind in ("deb", "rpm"):
    (stage / f"{kind}-origin").write_text(kind + "\n")

common = (repo / "deploy/linux/install-common.sh").read_text()
hooks = {
    "pre-install": "cv_check_abi\ncase ${1-} in install|upgrade) cv_prepare deb ;; [0-9]*) cv_prepare rpm ;; *) cv_fail 'Unexpected package-manager installation operation.' ;; esac\n",
    "post-install": "cv_finish\n",
    "pre-remove": "case ${1-} in remove|deconfigure|0) cv_prepare \"$(cat /usr/share/cvbbmso/install-origin)\"; cv_disable ;; esac\n",
    "post-remove": "case ${1-} in remove|purge|0) cv_removed ;; esac\n",
}
for name, body in hooks.items():
    path = stage / f"{name}.sh"
    path.write_text("#!/bin/sh\nset -eu\numask 022\n" + common + "\n" + body)
    path.chmod(0o755)

for name in ("install.sh", "uninstall.sh", "install-common.sh"):
    shutil.copyfile(repo / "deploy/linux" / name, stage / name)
    (stage / name).chmod(0o755)
shutil.copyfile(repo / "docs/deployment/linux-client.md", stage / "README.md")
