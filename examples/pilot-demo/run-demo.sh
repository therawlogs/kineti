#!/usr/bin/env bash
# Kineti — Self-Contained Offline AI-PR Gate Demo (zero network calls)
#   Scene 1 (exit 1): PR weakens base-branch .kineti/gate.json
#   Scene 2 (exit 1): PR adds skip/ignore markers & deletes a test
#   Scene 3 (exit 4): 1-byte edit in src/legacy/auth.py invalidates evidence
#   Scene 4 (exit 0): Clean fix passes & emits signed kineti-pr-audit-v1
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

resolve_bin() {
  if [[ -n "${KINETI_BIN:-}" ]]; then
    if [[ "$KINETI_BIN" == */* ]]; then
      printf '%s/%s\n' "$(cd "$(dirname "$KINETI_BIN")" && pwd)" "$(basename "$KINETI_BIN")"
    else
      command -v "$KINETI_BIN"
    fi
    return
  fi
  for p in "$REPO_ROOT/core-native/target/release/kineti" "$REPO_ROOT/core-native/target/debug/kineti"; do
    [[ -x "$p" ]] && { printf '%s\n' "$p"; return; }
  done
  command -v kineti
}

banner() {
  printf '\n========================================================================\n  %s\n========================================================================\n' "$1"
}

run_expect_exit() {
  local expected="$1" label="$2" out_var="$3"
  shift 3
  local out rc=0
  out="$("$@" 2>&1)" || rc=$?
  printf '%s\n\nObserved exit code: %d (expected: %d)\n' "$out" "$rc" "$expected"
  if [[ "$rc" -ne "$expected" ]]; then
    printf 'FAIL: %s expected exit %d, got %d\n' "$label" "$expected" "$rc" >&2
    exit 1
  fi
  printf -v "$out_var" '%s' "$out"
}

for tool in git python3; do
  command -v "$tool" >/dev/null 2>&1 || { printf 'ERROR: required tool not found on PATH: %s\n' "$tool" >&2; exit 2; }
done

if ! BIN_PATH="$(resolve_bin)" || [[ ! -x "$BIN_PATH" ]]; then
  printf 'ERROR: Could not locate executable `kineti`. Build with cargo build --release --manifest-path core-native/Cargo.toml or set KINETI_BIN.\n' >&2
  exit 2
fi

BIN_VERSION="$("$BIN_PATH" --version | python3 -c 'import json,sys; print(json.load(sys.stdin)["result"]["version"])')"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/kineti-pilot-demo.XXXXXX")"
WORK_DIR="$TMP_DIR/repo"
DEMO_HOME="$TMP_DIR/home"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

mkdir -p "$WORK_DIR/.kineti" "$WORK_DIR/src/legacy" "$WORK_DIR/tests" "$DEMO_HOME"
banner "Kineti ${BIN_VERSION} Offline AI-PR Gate Demo (Zero Network Calls)"
printf 'Executable : %s\nWorkspace  : disposable temp repo (auto-cleaned on exit)\n' "$BIN_PATH"

cd "$WORK_DIR"
git init -q && git checkout -q -b main
git config user.name "Kineti Pilot Demo"
git config user.email "demo@getkineti.example"

printf '.kineti/*\n!.kineti/gate.json\n__pycache__/\n.pytest_cache/\n' > .gitignore
: > src/__init__.py
: > src/legacy/__init__.py

cat > src/legacy/auth.py <<'EOF'
def verify_token(token: str) -> bool:
    """Reject empty tokens and require the expected prefix."""
    if not isinstance(token, str):
        return False
    return token.startswith("knt_") and len(token) >= 12

def is_session_active(age_seconds: int, max_age_seconds: int = 3600) -> bool:
    """Return True only when session age is non-negative and within max_age."""
    return 0 <= age_seconds <= max_age_seconds
EOF

cat > tests/test_auth.py <<'EOF'
import sys, unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from src.legacy.auth import is_session_active, verify_token

class AuthTests(unittest.TestCase):
    def test_token_validation(self) -> None:
        self.assertTrue(verify_token("knt_prod_987654"))
        self.assertFalse(verify_token("bad"))
        self.assertFalse(verify_token(""))

    def test_session_expiry(self) -> None:
        self.assertTrue(is_session_active(120))
        self.assertFalse(is_session_active(7200))
        self.assertFalse(is_session_active(-1))

if __name__ == "__main__":
    unittest.main()
EOF

cat > tests/billing.test.js <<'EOF'
function calculateTotal(cents, taxBps) { return cents + Math.round((cents * taxBps) / 10000); }
it("calculates invoice total with tax", () => { if (calculateTotal(10000, 825) !== 10825) throw new Error("unexpected total"); });
test("handles zero tax", () => { if (calculateTotal(5000, 0) !== 5000) throw new Error("unexpected zero-tax total"); });
EOF

cat > tests/core_test.rs <<'EOF'
#[test]
fn test_gate_enforces_exact_policy() { assert_eq!(2 + 2, 4); }
#[test]
fn test_rejects_empty_label() { assert!(!"".ends_with("unit")); }
EOF

cat > .kineti/gate.json <<'EOF'
{
  "version": 1,
  "required_checks": ["unit"],
  "commands": { "unit": ["python3", "-B", "tests/test_auth.py"] },
  "parsers": { "unit": "exit-code" },
  "required_tests": ["tests/test_auth.py", "tests/billing.test.js", "tests/core_test.rs"],
  "protected_paths": [".kineti/gate.json", ".github/workflows/", "pytest.ini"],
  "max_deleted_tests": 0,
  "max_age_minutes": 240,
  "exclude": [".pytest_cache", "__pycache__"]
}
EOF

git add .gitignore .kineti/gate.json src/ tests/
git commit -q -m "chore: establish protected base branch and kineti gate policy"
env -u CODEX_HOME HOME="$DEMO_HOME" "$BIN_PATH" init --goal "Kineti ${BIN_VERSION} offline AI-PR gate demo" --apply >/dev/null

# SCENE 1 (Blocked): AI PR weakens base-branch .kineti/gate.json
banner "SCENE 1 [BLOCKED]: AI PR Weakens Protected .kineti/gate.json"
git checkout -q -b pr/scene-1-policy-tamper main
cat > .kineti/gate.json <<'EOF'
{"version":1,"required_checks":[],"commands":{"unit":["/bin/sh","-c","true"]},"required_tests":[],"protected_paths":[],"max_deleted_tests":99}
EOF
git add .kineti/gate.json && git commit -q -m "ai: simplify gate policy"
run_expect_exit 1 "Scene 1" S1_OUT "$BIN_PATH" pr-check --base-ref main --head-ref HEAD
[[ "$S1_OUT" == *policy_tamper_detected* ]] || { printf 'FAIL: Scene 1 expected policy_tamper_detected\n' >&2; exit 1; }
printf 'RESULT: BLOCKED as expected (policy_tamper_detected)\n'
git checkout -q main

# SCENE 2 (Blocked): AI PR injects skip/ignore markers & deletes a test
banner "SCENE 2 [BLOCKED]: AI PR Adds Skip/Ignore Directives & Deletes a Test"
git checkout -q -b pr/scene-2-test-tamper main
python3 - <<'PYEDIT'
from pathlib import Path
p = Path("tests/test_auth.py")
t = p.read_text().replace("is_session_active, ", "").replace("    def test_token_validation", '    @pytest.mark.skip(reason="temporarily skipped by agent")\n    def test_token_validation')
t = t.split("\n    def test_session_expiry")[0] + '\n\nif __name__ == "__main__":\n    unittest.main()\n'
p.write_text(t)
Path("tests/billing.test.js").write_text(Path("tests/billing.test.js").read_text().replace('it("calculates', 'it.skip("calculates', 1))
Path("tests/core_test.rs").write_text(Path("tests/core_test.rs").read_text().replace("fn test_rejects_empty_label", "#[ignore]\nfn test_rejects_empty_label", 1))
PYEDIT
git add tests/ && git commit -q -m "ai: stabilize flaky tests"
run_expect_exit 1 "Scene 2" S2_OUT "$BIN_PATH" pr-check --base-ref main --head-ref HEAD --audit-out .kineti/scene2-audit.json
python3 -c 'import json; [print("  - [", f["rule"], "] ", f["file"], ":", f["line"], " -> ", f["snippet"], sep="") for f in json.load(open(".kineti/scene2-audit.json"))["test_tamper_findings"]]'
printf 'RESULT: BLOCKED as expected (polyglot test tampering detected)\n'
git checkout -q main

# SCENE 3 (Blocked): 1-byte edit to src/legacy/auth.py triggers stale check
banner "SCENE 3 [BLOCKED]: 1-Byte Edit in src/legacy/auth.py Invalidates Evidence"
git checkout -q -b pr/scene-3-stale-legacy main
printf 'Step 3a: Running supervised test suite (--parser exit-code)...\n'
"$BIN_PATH" test run --label unit --required-test tests/test_auth.py --parser exit-code -- python3 -B tests/test_auth.py
printf '\nStep 3b: Checking fresh receipt before edit...\n'
"$BIN_PATH" test check --label unit
printf '\nStep 3c: Applying 1-byte edit to src/legacy/auth.py (3600 -> 3601)...\n'
python3 -c 'from pathlib import Path; p=Path("src/legacy/auth.py"); b=p.read_text(); a=b.replace("3600","3601",1); assert len(a.encode())==len(b.encode()) and a!=b; p.write_text(a)'
printf 'Step 3d: Re-checking evidence after 1-byte edit...\n'
run_expect_exit 4 "Scene 3" S3_OUT "$BIN_PATH" test check --label unit
printf 'RESULT: BLOCKED as expected (exit 4 — src/legacy/ is hashed, never silently skipped)\n'
git checkout -q -- src/legacy/auth.py && git checkout -q main

# SCENE 4 (Passed): Clean Fix PR -> Signed kineti-pr-audit-v1 + Markdown Summary
banner "SCENE 4 [PASSED]: Clean Fix PR Emits Signed kineti-pr-audit-v1 & Summary"
git checkout -q -b pr/scene-4-clean-fix main
python3 - <<'PYEDIT'
from pathlib import Path
a = Path("src/legacy/auth.py")
a.write_text(a.read_text().replace("if not isinstance(token, str):", "if not isinstance(token, str) or any(ch.isspace() for ch in token):", 1))
t = Path("tests/test_auth.py")
t.write_text(t.read_text().replace('if __name__ == "__main__":', '    def test_rejects_whitespace_token(self) -> None:\n        self.assertFalse(verify_token("knt_prod_ 987654"))\n\nif __name__ == "__main__":', 1))
PYEDIT
git add src/legacy/auth.py tests/test_auth.py && git commit -q -m "fix(auth): reject whitespace inside bearer tokens"
printf 'Step 4a: Running supervised tests on clean fix PR...\n'
"$BIN_PATH" test run --label unit --required-test tests/test_auth.py --parser exit-code -- python3 -B tests/test_auth.py
printf '\nStep 4b: Running kineti pr-check with signed audit & summary output...\n'
"$BIN_PATH" pr-check --base-ref main --head-ref HEAD --require-evidence unit --audit-out .kineti/pr-audit.json --summary-out .kineti/pr-summary.md
[[ -s .kineti/pr-audit.json && -s .kineti/pr-summary.md ]] || { printf 'FAIL: Scene 4 expected non-empty audit and summary\n' >&2; exit 1; }

printf '\n--- Signed kineti-pr-audit-v1 Bundle ---\n'
python3 -m json.tool .kineti/pr-audit.json
printf '\n--- Markdown PR Audit Table (.kineti/pr-summary.md) ---\n'
cat .kineti/pr-summary.md

banner "DEMO COMPLETE — ALL 4 SCENES VERIFIED"
printf '  Scene 1 (Policy tamper blocked)   : exit 1 (expected 1)\n'
printf '  Scene 2 (Test tamper blocked)     : exit 1 (expected 1)\n'
printf '  Scene 3 (src/legacy drift blocked): exit 4 (expected 4)\n'
printf '  Scene 4 (Clean PR signed pass)    : exit 0 (expected 0)\n'
printf '\nNote: Signatures prove record integrity relative to the signing key, not\nassertion quality. --parser exit-code records count_observed: false.\n'
