#!/usr/bin/env python3
"""Shared CI release, publication, and acceptance helpers (stdlib only)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request

_GENERIC_HOST_PATHS = frozenset({
    "/", "/tmp", "/usr", "/opt", "/var", "/etc", "/bin", "/lib",
    "/home", "/Users", "/private", "/private/tmp", "/private/var",
})
_FIXED_HOST_NEEDLES = (
    b"/home/runner/",
    b"/Users/runner/",
    b"/.kineti/cargo-home",
    b"/.kineti/ci-home",
    b"C:\\Users\\runneradmin\\",
    b"D:\\a\\kineti\\",
)


def build_release_encoded_rustflags(
    target: str, root: Path, orig_home: Path, env: dict[str, str]
) -> str:
    """Build CARGO_ENCODED_RUSTFLAGS strictly for release binary compilation."""
    is_windows = "-windows-" in target
    flags = [] if is_windows else ["-C", "force-unwind-tables=no"]
    if target.endswith(("-linux-musl", "-linux-gnu")):
        flags.extend(["-C", "link-arg=-Wl,--gc-sections"])
    elif target.endswith("-apple-darwin"):
        flags.extend(["-C", "link-arg=-Wl,-dead_strip"])

    # Deduplicate keeping the highest priority alias, then sort by ascending
    # prefix length so rustc's last-match-wins selects the most specific prefix.
    candidates = [
        (1, orig_home, "/home"),
        (2, Path(env["HOME"]), "/ci-home"),
        (3, Path(env["RUSTUP_HOME"]), "/rustup"),
        (4, root, "/src"),
        (5, Path(env["CARGO_HOME"]), "/cargo"),
    ]
    prefix_map: dict[str, tuple[int, str]] = {}
    for priority, path, alias in candidates:
        for variant in (str(path), str(path.resolve())):
            cleaned = variant.rstrip("/\\") if variant not in ("/", "\\") else variant
            if len(cleaned) < 4 or cleaned == "/":
                continue
            prev = prefix_map.get(cleaned)
            if prev is None or priority > prev[0]:
                prefix_map[cleaned] = (priority, alias)

    for prefix, (_, alias) in sorted(prefix_map.items(), key=lambda kv: (len(kv[0]), kv[0])):
        flags.append(f"--remap-path-prefix={prefix}={alias}")
    return "\x1f".join(flags)


def check_binary_host_paths(binary: bytes, paths: list[Path]) -> None:
    """Fail if build-host paths or CI runner directories appear in a release binary."""
    needles: list[bytes] = list(_FIXED_HOST_NEEDLES)
    for path in paths:
        for variant in (str(path), str(path.resolve())):
            cleaned = variant.rstrip("/\\") if variant not in ("/", "\\") else variant
            if len(cleaned) < 4 or cleaned in _GENERIC_HOST_PATHS:
                continue
            raw = os.fsencode(cleaned)
            if raw not in needles:
                needles.append(raw)
    for needle in needles:
        if needle in binary:
            raise RuntimeError(
                f"Absolute build-host path leaked into prebuilt release binary: {needle!r}"
            )


def assert_host_os_arch(expected_os: str, expected_machine: str, context: str) -> None:
    """Verify the current runner matches the expected OS and machine architecture."""
    assert platform.system() == expected_os, f"wrong actual {context} runner OS"
    assert platform.machine() == expected_machine, f"wrong actual {context} runner architecture"


def http_json(url: str, headers: dict[str, str], timeout: int = 30):
    """Fetch and decode a JSON HTTP response."""
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode())


def cmd_validate(_args: argparse.Namespace) -> None:
    """Run native candidate validation with release-only RUSTFLAGS and hygiene checks."""
    root = Path.cwd()
    orig_home = Path.home()
    target = os.environ["TARGET"]
    key = os.environ["KEY"]
    assert_host_os_arch(os.environ["EXPECTED_OS"], os.environ["EXPECTED_MACHINE"], "validation")
    assert subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == os.environ["GITHUB_SHA"]
    subprocess.run(["git", "diff", "--exit-code"], check=True)

    artifacts = root / ".kineti/native-artifacts"
    artifacts.mkdir(parents=True)
    identity = json.loads(subprocess.check_output([sys.executable, "scripts/native-runner-identity.py"], text=True))
    identity.update(
        runner_label=os.environ["RUNNER_LABEL"],
        candidate_kind="unpublished development validation",
        target=target,
    )
    (artifacts / "runner.json").write_text(json.dumps(identity, indent=2) + "\n")
    print(json.dumps({"runner": identity}), flush=True)

    env = dict(os.environ)
    env.update(
        HOME=str(root / ".kineti/ci-home"),
        USERPROFILE=str(root / ".kineti/ci-home"),
        CODEX_HOME=str(root / ".kineti/ci-codex"),
        CARGO_HOME=str(root / ".kineti/cargo-home"),
        CARGO_TARGET_DIR=str(root / "core-native/target"),
        CARGO_BUILD_TARGET=target,
        RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(orig_home / ".rustup")),
    )
    for name in ["HOME", "CODEX_HOME", "CARGO_HOME", "CARGO_TARGET_DIR"]:
        Path(env[name]).mkdir(parents=True, exist_ok=True)
    with open(os.environ["GITHUB_ENV"], "a") as shared:
        for name in ["HOME", "USERPROFILE", "CODEX_HOME", "CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTUP_HOME"]:
            shared.write(name + "=" + env[name] + "\n")

    tracked = subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0")
    assert not any(
        (p.startswith(".kineti/") or "/.kineti/" in p) and p != ".kineti/gate.json"
        for p in tracked
        if p
    ), "runtime files must not be tracked"
    source = {p: hashlib.sha256((root / p).read_bytes()).hexdigest() for p in tracked if p and (root / p).is_file()}
    (artifacts / "source-manifest.json").write_text(
        json.dumps({"commit": os.environ["GITHUB_SHA"], "files": source}, indent=2) + "\n"
    )

    records = []

    def run(label: str, argv: list[str], timezone: str = "UTC", timeout: int = 1200, extra_env=None) -> bytes:
        current = dict(env, TZ=timezone)
        if extra_env:
            current.update(extra_env)
        start = time.monotonic()
        result = subprocess.run(argv, env=current, capture_output=True, timeout=timeout)
        (artifacts / (label + ".stdout")).write_bytes(result.stdout)
        (artifacts / (label + ".stderr")).write_bytes(result.stderr)
        row = {
            "label": label,
            "argv": argv,
            "exit": result.returncode,
            "elapsed_seconds": time.monotonic() - start,
            "environment": {
                k: current.get(k, "")
                for k in ["TZ", "HOME", "CODEX_HOME", "CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTUP_HOME", "PATH"]
            },
            "stdout_sha256": hashlib.sha256(result.stdout).hexdigest(),
            "stderr_sha256": hashlib.sha256(result.stderr).hexdigest(),
        }
        records.append(row)
        (artifacts / "commands.json").write_text(json.dumps(records, indent=2) + "\n")
        print(json.dumps({"command": row}), flush=True)
        print(result.stdout.decode(errors="replace"), end="", flush=True)
        print(result.stderr.decode(errors="replace"), end="", flush=True)
        if result.returncode:
            raise SystemExit(result.returncode)
        return result.stdout

    run("installer-policy", ["node", "scripts/test-native-installer.cjs"])
    run("fmt", ["cargo", "fmt", "--manifest-path", "core-native/Cargo.toml", "--check"])
    run("clippy", ["cargo", "clippy", "--locked", "--manifest-path", "core-native/Cargo.toml", "--all-targets", "--", "-D", "warnings"])
    release_flags = build_release_encoded_rustflags(target, root, orig_home, env)
    run(
        "build",
        ["cargo", "build", "--release", "--locked", "--manifest-path", "core-native/Cargo.toml", "--target", target],
        extra_env={"CARGO_ENCODED_RUSTFLAGS": release_flags},
    )
    exe_suffix = ".exe" if "-windows-" in target else ""
    gate_path = root / "core-native/target" / target / "release" / ("kineti" + exe_suffix)
    gate_bytes = gate_path.read_bytes()
    binary_sha = hashlib.sha256(gate_bytes).hexdigest()
    check_binary_host_paths(
        gate_bytes,
        [orig_home, root, Path(env["HOME"]), Path(env["CARGO_HOME"]), Path(env["RUSTUP_HOME"])],
    )
    gate = str(gate_path)

    run("init", [gate, "init", "--goal", "Build universal agent harness with cryptographic verification", "--codex-home", env["CODEX_HOME"], "--apply"])
    argv = ["cargo", "test", "--locked", "--manifest-path", "core-native/Cargo.toml"]
    run("spend-check", [gate, "spend", "check"])
    run("status", [gate, "status"])
    trust = json.loads(run("verify-status", [gate, "verify", "--status"]))["result"]
    assert trust["declared"] == argv and trust["trusted"] is False, "declaration changed or unexpectedly trusted"
    listing = run("test-inventory", argv + ["--", "--list"])
    tests = [line.split(": test")[0] for line in listing.decode().splitlines() if line.endswith(": test")]
    (artifacts / "test-inventory.json").write_text(
        json.dumps({"argv": argv + ["--", "--list"], "tests": tests, "registered_count": len(tests)}, indent=2) + "\n"
    )
    for label, timezone in [("native-utc", "UTC"), ("native-kolkata", "Asia/Kolkata")]:
        command = [
            gate, "test", "run", "--label", label, "--timeout", "600",
            "--required-test", "core-native/crates/kineti-cli/src",
            "--required-test", "core-native/crates/kineti-cli/tests",
        ]
        for name in [
            "TZ", "CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER",
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER",
            "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER",
        ]:
            command += ["--env-name", name]
        for path in ["core-native/Cargo.toml", "core-native/Cargo.lock", "core-native/crates/kineti-cli/Cargo.toml"]:
            command += ["--artifact", path]
        try:
            receipt = json.loads(run(label + "-run", command + ["--"] + argv, timezone, 720))["result"]
        except SystemExit:
            ev_path = root / ".kineti/evidence.jsonl"
            if ev_path.is_file():
                try:
                    ev_lines = [ln for ln in ev_path.read_text(errors="replace").splitlines() if ln.strip()]
                    if ev_lines:
                        last = json.loads(ev_lines[-1])
                        print(
                            json.dumps(
                                {
                                    "failed_receipt_summary": {
                                        "label": last.get("label"),
                                        "exit_code": last.get("exit_code"),
                                        "mutated_during_run": last.get("mutated_during_run"),
                                        "verification": last.get("verification"),
                                    }
                                }
                            ),
                            file=sys.stderr,
                            flush=True,
                        )
                except Exception:
                    pass
            raise
        assert receipt["outcome"] == "passed" and receipt["verification"]["failed"] == 0 and receipt["verification"]["skipped"] == 0
        checked = json.loads(run(label + "-check", [gate, "test", "check", "--label", label, "--expect-argv", json.dumps(argv)], timezone))["result"]
        assert checked["status"] == "fresh"
    run("self-test", [gate, "self-test"])

    shutil.copyfile(gate, artifacts / ("kineti-" + key + exe_suffix))
    for name in ["evidence.jsonl", "evidence-issuer.pem"]:
        shutil.copyfile(root / ".kineti" / name, artifacts / name)
    assert all(
        hashlib.sha256((root / p).read_bytes()).hexdigest() == digest
        for p, digest in source.items()
    ), "tracked source changed during validation"
    configured_version = json.loads((root / "package.json").read_text())["version"]
    manifest = {
        "commit": os.environ["GITHUB_SHA"],
        "runner": identity,
        "binary_sha256": binary_sha,
        "configured_version": configured_version,
        "candidate_kind": "unpublished release candidate; publication requires separate approval",
        "declared_build_inputs": {
            path: source[path]
            for path in ["core-native/Cargo.toml", "core-native/Cargo.lock", "core-native/crates/kineti-cli/Cargo.toml"]
        },
        "source_manifest_sha256": hashlib.sha256((artifacts / "source-manifest.json").read_bytes()).hexdigest(),
        "release_host_path_hygiene": True,
    }
    (artifacts / "build-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps({"validation_passed": True, "registered_test_count": len(tests), "manifest": manifest}), flush=True)


def cmd_candidate_kind(_args: argparse.Namespace) -> None:
    """Write candidate-kind.json for assembled unpublished release candidates."""
    ver = json.loads(Path("package.json").read_text())["version"]
    Path(".kineti/packages/candidate-kind.json").write_text(
        json.dumps(
            {
                "commit": os.environ["GITHUB_SHA"],
                "kind": "unpublished final release candidate",
                "version": ver,
                "not_acceptance_for": "published packages until exact-archive approval and published-package recheck",
            },
            indent=2,
        )
        + "\n"
    )


def cmd_install_candidate(_args: argparse.Namespace) -> None:
    """Install and verify candidate Cargo and npm routes outside the checkout."""
    root = Path.cwd()
    assert_host_os_arch(os.environ["EXPECTED_OS"], os.environ["EXPECTED_MACHINE"], "install")
    env = dict(
        os.environ,
        HOME=str(root / ".kineti/install-home"),
        CODEX_HOME=str(root / ".kineti/install-codex"),
        CARGO_HOME=str(root / ".kineti/cargo-home"),
        RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
    )
    for name in ["HOME", "CODEX_HOME", "CARGO_HOME"]:
        Path(env[name]).mkdir(parents=True, exist_ok=True)
    work = Path(os.environ["RUNNER_TEMP"]) / "kineti-repair-install-acceptance"
    argv = [
        sys.executable, "scripts/accept-native-install.py",
        "--artifacts", ".kineti/packages",
        "--target", os.environ["KEY"],
        "--rust-target", os.environ["TARGET"],
        "--work-root", str(work),
    ]
    subprocess.run(argv, env=env, check=True, timeout=1500)
    report_path = work / os.environ["KEY"] / "report.json"
    report = json.loads(report_path.read_text())
    configured_version = json.loads((root / "package.json").read_text())["version"]
    report.update(
        commit=os.environ["GITHUB_SHA"],
        candidate_kind=f"unpublished {configured_version} release candidate; not publication authority",
        actual_runner=json.loads(subprocess.check_output([sys.executable, "scripts/native-runner-identity.py"], env=env, text=True)),
    )
    report_path.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2), flush=True)


def cmd_publish_preflight(_args: argparse.Namespace) -> None:
    """Verify npm token (when present) and confirm target versions are unpublished."""
    ver = os.environ["VERSION"]
    pub_crates = os.environ["PUBLISH_CRATES"] == "true"
    pub_npm = os.environ["PUBLISH_NPM"] == "true"
    ua = {"User-Agent": f"kineti-release/{ver}"}

    if pub_npm and os.environ.get("NPM_TOKEN"):
        try:
            body = http_json(
                "https://registry.npmjs.org/-/whoami",
                {"Authorization": f"Bearer {os.environ['NPM_TOKEN']}", **ua},
            )
            print(f"npm_whoami_ok=true user={body.get('username', '<ok>')}")
        except urllib.error.HTTPError as exc:
            raise SystemExit(f"ERROR: NPM_TOKEN failed authentication (HTTP {exc.code})")

    def exists(url: str) -> bool:
        req = urllib.request.Request(url, headers=ua)
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                return resp.status == 200
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                return False
            raise

    if pub_crates and exists(f"https://crates.io/api/v1/crates/kineti-cli/{ver}"):
        raise SystemExit(f"ERROR: kineti-cli {ver} already exists on crates.io")
    if pub_npm and exists(f"https://registry.npmjs.org/kineti/{ver}"):
        raise SystemExit(f"ERROR: kineti@{ver} already exists on npm")
    print("preflight_registries_unoccupied=true")


def cmd_wait_crates(_args: argparse.Namespace) -> None:
    """Poll crates.io until the newly published kineti-cli version is visible."""
    ver = os.environ["VERSION"]
    url = f"https://crates.io/api/v1/crates/kineti-cli/{ver}"
    last_err = None
    for _ in range(1, 13):
        try:
            data = http_json(url, {"User-Agent": f"kineti-release/{ver}"})
            checksum = str(data["version"]["checksum"])
            print("published_crates_version=" + str(data["version"]["num"]))
            print("published_crates_sha256=" + checksum)
            print("crates_sha256_matches_reviewed=" + str(checksum == os.environ["EXPECTED_CARGO_SHA256"]).lower())
            return
        except urllib.error.HTTPError as exc:
            last_err = exc
            time.sleep(10)
    raise SystemExit(f"ERROR: crates.io API did not return kineti-cli {ver} after publish: {last_err}")


def cmd_wait_npm(_args: argparse.Namespace) -> None:
    """Poll npm until the newly published kineti tarball is visible and digest-verified."""
    ver = os.environ["VERSION"]
    url = f"https://registry.npmjs.org/kineti/{ver}"
    last_err = None
    for attempt in range(1, 31):
        try:
            meta = http_json(
                f"{url}?_t={int(time.time())}",
                {"User-Agent": f"kineti-release/{ver}", "Cache-Control": "no-cache"},
            )
            tarball_url = meta["dist"]["tarball"]
            with urllib.request.urlopen(tarball_url, timeout=60) as resp:
                raw = resp.read()
            actual = hashlib.sha256(raw).hexdigest()
            print(f"published_npm_version={meta['version']} attempt={attempt}")
            print("published_npm_tarball=" + tarball_url)
            print("published_npm_sha256=" + actual)
            assert actual == os.environ["EXPECTED_NPM_SHA256"], "Published npm tarball SHA-256 differs from reviewed archive"
            return
        except urllib.error.HTTPError as exc:
            last_err = exc
            time.sleep(10)
    raise SystemExit(f"ERROR: npm registry did not return kineti@{ver} after 5 minutes: {last_err}")


def cmd_verify_published(_args: argparse.Namespace) -> None:
    """Verify exact published registry archives via accept-native-install.py."""
    root = Path.cwd()
    ver = os.environ["VERSION"]
    assert_host_os_arch(os.environ["EXPECTED_OS"], os.environ["EXPECTED_MACHINE"], "published-install")
    assert subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == os.environ["GITHUB_SHA"]
    env = dict(
        os.environ,
        HOME=str(root / f".kineti/published-{ver}-home"),
        CODEX_HOME=str(root / f".kineti/published-{ver}-codex"),
        CARGO_HOME=str(root / f".kineti/published-{ver}-cargo"),
        npm_config_cache=str(root / f".kineti/published-{ver}-npm-cache"),
        RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
    )
    for name in ["HOME", "CODEX_HOME", "CARGO_HOME", "npm_config_cache"]:
        Path(env[name]).mkdir(parents=True, exist_ok=True)
    work = Path(os.environ["RUNNER_TEMP"]) / f"kineti-published-{ver}-acceptance"
    argv = [
        sys.executable, "scripts/accept-native-install.py",
        "--published-registry", "--version", ver,
        "--artifacts", f".kineti/published-{ver}/packages",
        "--expected-cargo-sha256", os.environ["EXPECTED_CARGO_SHA256"],
        "--expected-npm-sha256", os.environ["EXPECTED_NPM_SHA256"],
        "--target", os.environ["TARGET_KEY"],
        "--rust-target", os.environ["RUST_TARGET"],
        "--work-root", str(work),
    ]
    subprocess.run(argv, env=env, check=True, timeout=1500)
    report_path = work / os.environ["TARGET_KEY"] / "report.json"
    report = json.loads(report_path.read_text())
    report.update(
        actual_runner=json.loads(subprocess.check_output([sys.executable, "scripts/native-runner-identity.py"], env=env, text=True)),
        acceptance_kind=f"exact published {ver} registry packages; no publication authority",
        acceptance_script_sha256=hashlib.sha256((root / "scripts/accept-native-install.py").read_bytes()).hexdigest(),
    )
    assert report["installation_source"] == "published registry names"
    assert report["cargo_registry_cached_crate_verified"] and report["npm_installed_payload_and_assets_match_reviewed_archive"]
    report_path.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2), flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    handlers = {
        "validate": cmd_validate,
        "candidate-kind": cmd_candidate_kind,
        "install-candidate": cmd_install_candidate,
        "publish-preflight": cmd_publish_preflight,
        "wait-crates": cmd_wait_crates,
        "wait-npm": cmd_wait_npm,
        "verify-published": cmd_verify_published,
    }
    for name, fn in handlers.items():
        sp = sub.add_parser(name)
        sp.set_defaults(func=fn)
    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
