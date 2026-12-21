#!/usr/bin/env python3
"""Verify release version parity across manifests/docs/website and internal website links."""

from __future__ import annotations

import json
import re
import sys
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SEMVER_RE = re.compile(r"\bv?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\b")


class LinkAndIdParser(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.refs: list[tuple[str, str]] = []
        self.ids: set[str] = set()

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        for key, val in attrs:
            if not val:
                continue
            if key == "id":
                self.ids.add(val)
            elif key in ("href", "src"):
                self.refs.append((key, val))


def read_text(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def parse_semver_tuple(ver: str) -> tuple[int, int, int] | None:
    match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.-]+)?", ver)
    if not match:
        return None
    return tuple(int(match.group(i)) for i in (1, 2, 3))


def main() -> int:
    errors: list[str] = []

    pkg = json.loads(read_text("package.json"))
    source_version = pkg.get("version")
    source_tuple = parse_semver_tuple(source_version) if isinstance(source_version, str) else None
    if not isinstance(source_version, str) or not source_version or source_tuple is None:
        errors.append("package.json missing valid semver string version")
        source_version = ""

    server_json = json.loads(read_text("server.json"))
    if source_version and server_json.get("version") != source_version:
        errors.append(
            f"server.json version ({server_json.get('version')}) != package.json version ({source_version})"
        )
    server_packages = server_json.get("packages")
    if (
        not isinstance(server_packages, list)
        or not server_packages
        or (source_version and server_packages[0].get("version") != source_version)
    ):
        found_pkg_ver = server_packages[0].get("version") if server_packages else None
        errors.append(
            f"server.json packages[0].version ({found_pkg_ver}) != package.json version ({source_version})"
        )

    kineti_config = json.loads(read_text("kineti.config.json"))
    if source_version and kineti_config.get("version") != source_version:
        errors.append(
            f"kineti.config.json version ({kineti_config.get('version')}) != package.json version ({source_version})"
        )

    cargo_toml = read_text("core-native/Cargo.toml")
    m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', cargo_toml)
    if not m:
        errors.append("core-native/Cargo.toml missing [workspace.package] version")
    elif source_version and m.group(1) != source_version:
        errors.append(
            f"core-native/Cargo.toml version ({m.group(1)}) != package.json version ({source_version})"
        )

    install_sh = read_text("scripts/install.sh")
    m = re.search(r'VERSION="\$\{KINETI_VERSION:-([^}]+)\}"', install_sh)
    published_version = ""
    published_tuple: tuple[int, int, int] | None = None
    if not m:
        errors.append("scripts/install.sh missing KINETI_VERSION default")
    else:
        published_version = m.group(1)
        published_tuple = parse_semver_tuple(published_version)
        if published_tuple is None:
            errors.append(f"scripts/install.sh invalid semver default: {published_version}")

    if source_tuple is not None and published_tuple is not None:
        if published_version != source_version:
            changelog = read_text("CHANGELOG.md")
            first_heading = next(
                (line.strip() for line in changelog.splitlines() if line.startswith("## ")),
                "",
            )
            has_rc_heading = bool(
                re.match(rf"^##\s+{re.escape(source_version)}\b", first_heading)
                and any(tag in first_heading.lower() for tag in ("candidate", "unreleased"))
            )
            if not (published_tuple < source_tuple and has_rc_heading):
                errors.append(
                    f"scripts/install.sh live version ({published_version}) != package.json ({source_version}) "
                    f"without an active '## {source_version} ... (candidate|unreleased)' heading in CHANGELOG.md"
                )

    allowlist_words = ("upcoming", "upgrade", "legacy", "prior", "histor", "dated", "approvals")

    # Source / candidate docs must reference source_version and avoid stale 1.0.0 / 1.1.0 / 1.2.0 leakage.
    if source_version:
        source_docs = [
            "SECURITY.md",
            "CONTRIBUTING.md",
            "core-native/README.md",
            "core-native/crates/kineti-cli/README.md",
            "examples/pilot-demo/README.md",
            "install.sh",
        ]
        for rel in source_docs:
            text = read_text(rel)
            if source_version not in text:
                errors.append(f"{rel} does not reference source version {source_version}")
            if rel == "SECURITY.md":
                continue
            for bad_ver in ("1.0.0", "1.1.0", "1.2.0"):
                if bad_ver == source_version:
                    continue
                for line_no, line in enumerate(text.splitlines(), 1):
                    if bad_ver in line:
                        low = line.lower()
                        if any(word in low for word in allowlist_words):
                            continue
                        errors.append(
                            f"{rel}:{line_no} contains unexpected stale version '{bad_ver}': {line.strip()}"
                        )

    # Live published surfaces must match published_version (allowing explicit upcoming/historical annotations).
    if published_version:
        live_surfaces = [
            "website/index.html",
            "website/docs.html",
            "website/terms.html",
            "website/security.html",
            "website/privacy.html",
            "README.md",
            "docs/PILOT-OFFER-AND-OUTREACH.md",
        ]
        for rel in live_surfaces:
            text = read_text(rel)
            if published_version not in text:
                errors.append(f"{rel} does not reference live published version {published_version}")
            for stale_art in (
                "kineti-1.1.0",
                "v1.1.0/",
                "kineti@1.1.0",
                "kineti-1.2.0",
                "v1.2.0/",
                "kineti@1.2.0",
            ):
                if stale_art in text:
                    errors.append(f"{rel} contains stale release artifact/tag reference: {stale_art}")
            strict_legal = rel in ("website/terms.html", "website/security.html", "website/privacy.html")
            for line_no, line in enumerate(text.splitlines(), 1):
                for match in SEMVER_RE.finditer(line):
                    found = match.group(1)
                    if found.startswith("1.") and found != published_version:
                        low = line.lower()
                        if not strict_legal and any(word in low for word in allowlist_words):
                            continue
                        errors.append(
                            f"{rel}:{line_no} contains version {found} != live {published_version}: {line.strip()}"
                        )

    outreach = read_text("docs/PILOT-OFFER-AND-OUTREACH.md")
    for forbidden in ("Ed25519-signed", "Ed25519 audit packs"):
        if forbidden in outreach:
            errors.append(f"docs/PILOT-OFFER-AND-OUTREACH.md contains stale text: {forbidden!r}")

    security_md = read_text("SECURITY.md")
    if "ML-DSA-87" not in security_md:
        errors.append("SECURITY.md missing expected 'ML-DSA-87' signing policy")
    for forbidden in ("Kineti 1.0", "An Ed25519 signature"):
        if forbidden in security_md:
            errors.append(f"SECURITY.md contains stale text: {forbidden!r}")

    demo_sh = read_text("examples/pilot-demo/run-demo.sh")
    if "Kineti 1.0" in demo_sh:
        errors.append("examples/pilot-demo/run-demo.sh contains stale text: 'Kineti 1.0'")

    for legacy_rel in ("public/privacy.html", "public/terms.html"):
        if (ROOT / legacy_rel).exists():
            errors.append(f"stale unreferenced duplicate HTML still exists: {legacy_rel}")

    action_verify = ROOT / "scripts" / "action-verify.sh"
    if not action_verify.is_file() or action_verify.stat().st_size == 0:
        errors.append("scripts/action-verify.sh must exist and be non-empty")

    action_lines = read_text("action.yml").splitlines()
    run_blocks: list[tuple[int, str]] = []
    idx = 0
    while idx < len(action_lines):
        line = action_lines[idx]
        m_block = re.match(r"^(\s*)run:\s*[|>][-+]?\s*$", line)
        if m_block:
            key_indent = len(m_block.group(1))
            start_line = idx + 1
            block_lines: list[str] = []
            idx += 1
            while idx < len(action_lines):
                cur = action_lines[idx]
                if cur.strip() == "":
                    block_lines.append("")
                    idx += 1
                    continue
                cur_indent = len(cur) - len(cur.lstrip(" "))
                if cur_indent <= key_indent:
                    break
                block_lines.append(cur)
                idx += 1
            run_blocks.append((start_line, "\n".join(block_lines)))
            continue
        m_inline = re.match(r"^\s*run:\s*(.+)$", line)
        if m_inline and not m_inline.group(1).startswith("#"):
            run_blocks.append((idx + 1, m_inline.group(1)))
        idx += 1

    if not run_blocks:
        errors.append("action.yml: expected at least one step run block")
    for start_line, block_text in run_blocks:
        if len(block_text) > 18_000:
            errors.append(
                f"action.yml:{start_line} run block length {len(block_text)} exceeds 18000-char limit (GitHub Actions cap is 21000)"
            )
        if "${{" in block_text:
            errors.append(
                f"action.yml:{start_line} run block must not contain '${{{{' template expressions"
            )

    # Parse website/*.html and verify internal links & anchors resolve inside website/.
    website_dir = ROOT / "website"
    html_files = sorted(website_dir.glob("*.html"))
    parsed_pages: dict[Path, LinkAndIdParser] = {}
    for html_path in html_files:
        parser = LinkAndIdParser()
        parser.feed(html_path.read_text(encoding="utf-8"))
        parsed_pages[html_path] = parser

    for html_path, parser in parsed_pages.items():
        rel_src = html_path.relative_to(ROOT)
        for attr, raw_ref in parser.refs:
            if raw_ref.startswith(("https://", "http://", "mailto:", "data:", "tel:")):
                continue
            if raw_ref.startswith("#"):
                anchor = raw_ref[1:]
                if anchor and anchor not in parser.ids:
                    errors.append(f"{rel_src}: broken same-page anchor #{anchor}")
                continue
            path_part, _, frag = raw_ref.partition("#")
            path_part, _, _query = path_part.partition("?")
            if not path_part:
                continue
            if path_part.startswith("/"):
                rel_target = path_part.lstrip("/")
                if rel_target == "":
                    candidates = [website_dir / "index.html"]
                else:
                    candidates = [
                        website_dir / rel_target,
                        website_dir / f"{rel_target}.html",
                        website_dir / rel_target / "index.html",
                    ]
            else:
                candidates = [
                    (html_path.parent / path_part),
                    (html_path.parent / f"{path_part}.html"),
                ]

            resolved = None
            for cand in candidates:
                try:
                    canon = cand.resolve()
                except OSError:
                    continue
                if not canon.is_relative_to(website_dir.resolve()):
                    continue
                if canon.is_file():
                    resolved = canon
                    break
            if resolved is None:
                errors.append(f"{rel_src}: {attr}={raw_ref!r} does not resolve under website/")
                continue
            if frag and resolved in parsed_pages and frag not in parsed_pages[resolved].ids:
                rel_dst = resolved.relative_to(ROOT)
                errors.append(
                    f"{rel_src}: {attr}={raw_ref!r} targets missing anchor #{frag} in {rel_dst}"
                )

    # Verify MITNC-1.0 license parity across LICENSE files, manifests, robots.txt, and website HTML.
    root_license_path = ROOT / "LICENSE"
    crate_license_path = ROOT / "core-native" / "crates" / "kineti-cli" / "LICENSE"
    if not root_license_path.is_file() or not crate_license_path.is_file():
        errors.append("LICENSE and core-native/crates/kineti-cli/LICENSE must both exist")
    else:
        root_license_bytes = root_license_path.read_bytes()
        crate_license_bytes = crate_license_path.read_bytes()
        if root_license_bytes != crate_license_bytes:
            errors.append("LICENSE and core-native/crates/kineti-cli/LICENSE must be byte-for-byte identical")
        if b"SPDX-License-Identifier: LicenseRef-MITNC-1.0" not in root_license_bytes:
            errors.append("LICENSE missing 'SPDX-License-Identifier: LicenseRef-MITNC-1.0'")

    if pkg.get("license") != "SEE LICENSE IN LICENSE":
        errors.append(
            f"package.json license ({pkg.get('license')!r}) != 'SEE LICENSE IN LICENSE'"
        )
    pkg_files = pkg.get("files")
    if not isinstance(pkg_files, list) or "LICENSE" not in pkg_files:
        errors.append("package.json files array must include 'LICENSE'")

    ws_block_match = re.search(r"(?ms)^\[workspace\.package\](.*?)(?=^\[|\Z)", cargo_toml)
    if ws_block_match and re.search(r'(?m)^license\s*=\s*"MIT"', ws_block_match.group(1)):
        errors.append('core-native/Cargo.toml [workspace.package] must not contain license = "MIT"')

    crate_cargo_toml = read_text("core-native/crates/kineti-cli/Cargo.toml")
    if not re.search(r'(?m)^license-file\s*=\s*"LICENSE"\s*$', crate_cargo_toml):
        errors.append('core-native/crates/kineti-cli/Cargo.toml must set license-file = "LICENSE"')
    if re.search(r"(?m)^license(?:\.workspace)?\s*=", crate_cargo_toml):
        errors.append("core-native/crates/kineti-cli/Cargo.toml must not set license or license.workspace alongside license-file")

    robots_path = website_dir / "robots.txt"
    if not robots_path.is_file():
        errors.append("website/robots.txt must exist")
    else:
        robots_text = robots_path.read_text(encoding="utf-8")
        for agent in ("ClaudeBot", "Claude-Web", "Claude-User", "Claude-SearchBot", "anthropic-ai"):
            if not re.search(
                rf"(?m)^User-agent:\s*{re.escape(agent)}\s*$\n^Disallow:\s*/\s*$",
                robots_text,
            ):
                errors.append(f"website/robots.txt missing 'Disallow: /' block for {agent}")

    for html_path in html_files:
        if "MIT license," in html_path.read_text(encoding="utf-8"):
            errors.append(f"{html_path.relative_to(ROOT)} contains stale footer text 'MIT license,'")

    if errors:
        for err in errors:
            print(f"check-site-and-docs error: {err}", file=sys.stderr)
        return 1

    print(
        f"check-site-and-docs OK (source_version={source_version}, published_version={published_version}, html_files={len(html_files)}, outreach=verified, license=MITNC-1.0)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
