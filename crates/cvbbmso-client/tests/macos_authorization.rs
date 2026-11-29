//! Tests the macOS authorization command without asking for root privileges.

#![cfg(target_os = "macos")]

use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const AUTHORIZATION: &str = include_str!("../src/desktop/macos/authorize.applescript");
const INSTALLER: &str = include_str!("../src/desktop/macos/install.sh");

fn succeeded(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn authorization_quotes_the_install_arguments_and_clears_the_root_environment() {
    let helper = AUTHORIZATION.split_once("\non run argv").unwrap().0;
    // Exercise the production command builder without its authorization entry.
    assert!(!helper.to_ascii_lowercase().contains("do shell script"));
    let preview = format!("{helper}\non run argv\nreturn installCommand(argv)\nend run");
    let source = "/Volumes/考试 O'Reilly $(printf substituted)/CVBBMSO.app";
    let cdhash = "0123456789abcdef0123456789abcdef01234567";
    let command = succeeded(
        Command::new("/usr/bin/osascript")
            .args([
                "-e",
                &preview,
                "--",
                r#"printf '%s\n' "$1" "$2" "${CVBBMSO_TEST_UNTRUSTED-unset}""#,
                source,
                cdhash,
            ])
            .output()
            .unwrap(),
    );
    let command = String::from_utf8(command).unwrap();
    let output = succeeded(
        Command::new("/bin/sh")
            .env("CVBBMSO_TEST_UNTRUSTED", "inherited")
            .args(["-c", &command])
            .output()
            .unwrap(),
    );
    assert_eq!(output, format!("{source}\n{cdhash}\nunset\n").as_bytes());
}

#[test]
fn the_installer_checks_privilege_before_touching_the_installation() {
    let uid = succeeded(Command::new("/usr/bin/id").arg("-u").output().unwrap());
    assert_ne!(uid, b"0\n", "run authorization tests as an ordinary user");
    succeeded(
        Command::new("/bin/bash")
            .args(["-n", "-c", INSTALLER])
            .output()
            .unwrap(),
    );
    let output = Command::new("/bin/bash")
        .args([
            "-p",
            "-c",
            INSTALLER,
            "cvbbmso-install",
            "/tmp/CVBBMSO.app",
            "0123456789abcdef0123456789abcdef01234567",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        b"Invalid application installation request.\n"
    );
}

const OLD_HASH: &str = "1111111111111111111111111111111111111111";
const NEW_HASH: &str = "2222222222222222222222222222222222222222";

struct Upgrade {
    root: tempfile::TempDir,
    source: PathBuf,
    install_dir: PathBuf,
}

impl Upgrade {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("Candidate CVBBMSO.app");
        let install_dir = root.path().join("Application Support");
        let fixture = Self {
            root,
            source,
            install_dir,
        };
        Self::bundle(
            &fixture.installed(),
            OLD_HASH,
            r#"
printf 'old %s\n' "$1" >> "$UPGRADE_ROOT/calls"
exit 1
"#,
        );
        Self::bundle(
            &fixture.source,
            NEW_HASH,
            r#"
printf 'new %s\n' "$1" >> "$UPGRADE_ROOT/calls"
case "$1" in
    status) ;;
    --recover-installed)
        /usr/bin/perl -MFcntl=:flock -e '
            open(my $inherited, "+<&=9") or die "missing inherited lock";
            open(my $contender, "+<", $ARGV[0]) or die "missing session lock";
            exit(flock($contender, LOCK_EX | LOCK_NB) ? 1 : 0);
        ' "$UPGRADE_INSTALL_DIR/session.lock"
        if [[ -f $UPGRADE_ROOT/recovery-fails ]]; then
            printf 'Fixture recovery failed.\n' >&2
            exit 1
        fi
        /bin/rm "$UPGRADE_ROOT/recovery-record"
        ;;
    launch)
        /usr/bin/perl -MFcntl=:flock -e '
            open(my $lock, "+<", $ARGV[0]) or die "missing session lock";
            exit(!flock($lock, LOCK_EX | LOCK_NB));
        ' "$UPGRADE_INSTALL_DIR/session.lock"
        ;;
    *) exit 2 ;;
esac
"#,
        );
        Self::executable(
            &fixture.root.path().join("codesign"),
            r#"
for bundle do :; done
if [[ $1 == --verify ]]; then
    if [[ -f $bundle/invalid-signature ]]; then
        printf 'Fixture signature rejected.\n' >&2
        exit 1
    fi
else
    printf 'CDHash=%s\n' "$(/bin/cat "$bundle/hash")"
fi
"#,
        );
        fs::write(fixture.root.path().join("calls"), "").unwrap();
        fs::write(fixture.root.path().join("recovery-record"), "old lease").unwrap();
        fixture
    }

    fn executable(path: &Path, script: &str) {
        fs::write(path, format!("#!/bin/bash\nset -euo pipefail\n{script}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn bundle(path: &Path, hash: &str, helper: &str) {
        let helpers = path.join("Contents/Helpers");
        fs::create_dir_all(&helpers).unwrap();
        fs::write(path.join("hash"), hash).unwrap();
        Self::executable(&helpers.join("cvbbmso-pf"), helper);
    }

    fn installed(&self) -> PathBuf {
        self.install_dir.join("CVBBMSO.app")
    }

    fn installed_hash(&self) -> String {
        fs::read_to_string(self.installed().join("hash")).unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root.path().join("calls")).unwrap()
    }

    fn run(&self) -> Output {
        // Sandboxed copy of the production script. Keep its real file operations
        // and flock, but direct them at the fixtures and run without privileges.
        let mut script = INSTALLER.to_owned();
        for (original, replacement) in [
            (
                "install_dir='/Library/Application Support/com.cvbbmso-client'",
                "install_dir=$UPGRADE_INSTALL_DIR",
            ),
            (
                "protected /Library\nprotected '/Library/Application Support'",
                "protected \"${install_dir%/*}\"",
            ),
            ("$EUID == 0 && ", ""),
            ("$metadata != 0:*", "$metadata != \"$EUID\":*"),
            ("/usr/sbin/chown -R root:wheel \"$staged\"\n", ""),
            ("/usr/bin/codesign", "\"$UPGRADE_ROOT/codesign\""),
        ] {
            assert!(
                script.contains(original),
                "installer fixture needs {original}"
            );
            script = script.replace(original, replacement);
        }
        Command::new("/bin/bash")
            .env_clear()
            .env("LC_ALL", "C")
            .env("UPGRADE_ROOT", self.root.path())
            .env("UPGRADE_INSTALL_DIR", &self.install_dir)
            .args(["-p", "-c", &script, "cvbbmso-install"])
            .arg(&self.source)
            .arg(NEW_HASH)
            .output()
            .unwrap()
    }
}

#[test]
fn the_verified_replacement_recovers_before_launch() {
    let upgrade = Upgrade::new();
    succeeded(upgrade.run());
    assert_eq!(upgrade.installed_hash(), NEW_HASH);
    assert_eq!(
        upgrade.calls(),
        "new status\nnew --recover-installed\nnew launch\n"
    );
    assert!(!upgrade.root.path().join("recovery-record").exists());
}

#[test]
fn an_active_session_blocks_replacement_and_recovery() {
    let upgrade = Upgrade::new();
    let active = File::create(upgrade.install_dir.join("session.lock")).unwrap();
    active.lock().unwrap();
    let result = upgrade.run();
    assert!(!result.status.success());
    assert_eq!(
        result.stderr,
        b"CVBBMSO is active. Close it before updating.\n"
    );
    assert_eq!(upgrade.installed_hash(), OLD_HASH);
    assert_eq!(upgrade.calls(), "");
}

#[test]
fn an_invalid_candidate_never_reaches_the_helper() {
    let upgrade = Upgrade::new();
    fs::write(upgrade.source.join("invalid-signature"), "").unwrap();
    let result = upgrade.run();
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"Fixture signature rejected.\n");
    assert_eq!(upgrade.installed_hash(), OLD_HASH);
    assert_eq!(upgrade.calls(), "");
}

#[test]
fn failed_recovery_rolls_back_the_app_without_launching() {
    let upgrade = Upgrade::new();
    fs::write(upgrade.root.path().join("recovery-fails"), "").unwrap();
    let result = upgrade.run();
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"Fixture recovery failed.\n");
    assert_eq!(upgrade.installed_hash(), OLD_HASH);
    assert_eq!(upgrade.calls(), "new status\nnew --recover-installed\n");
    assert_eq!(
        fs::read_to_string(upgrade.root.path().join("recovery-record")).unwrap(),
        "old lease"
    );
}
