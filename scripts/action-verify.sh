#!/usr/bin/env bash
# Executed by action.yml (verify step); inputs arrive via env vars.
set -euo pipefail

AUDIT_OUT="$INPUT_AUDIT_OUT"
SUMMARY_OUT="$INPUT_SUMMARY_OUT"
PACKET_OUT="$INPUT_PACKET_OUT"
BASELINE_OUT="$INPUT_BASELINE_OUT"
VERDICT="blocked"
OUTPUTS_SAFE=0
PR_CHECK_RAN=0
BASELINE_WRITTEN=0
OUTPUTS_WRITTEN=0
WORK_TMP="$(mktemp -d "${RUNNER_TEMP:-/tmp}/kineti-pr-gate.XXXXXX")"

publish_results() {
  if [[ "$PR_CHECK_RAN" -eq 1 && "$INPUT_WRITE_STEP_SUMMARY" == "true" && -n "${GITHUB_STEP_SUMMARY:-}" && -n "$SUMMARY_OUT" && -f "$SUMMARY_OUT" ]]; then
    cat "$SUMMARY_OUT" >> "$GITHUB_STEP_SUMMARY" || true
    printf '\n' >> "$GITHUB_STEP_SUMMARY" || true
  fi
  if [[ "$OUTPUTS_WRITTEN" -eq 0 && -n "${GITHUB_OUTPUT:-}" ]]; then
    OUTPUTS_WRITTEN=1
    printf 'verdict=%s\n' "$VERDICT" >> "$GITHUB_OUTPUT" || true
    if [[ "$OUTPUTS_SAFE" -eq 1 ]]; then
      printf 'audit-path=%s\n' "$AUDIT_OUT" >> "$GITHUB_OUTPUT" || true
      printf 'summary-path=%s\n' "$SUMMARY_OUT" >> "$GITHUB_OUTPUT" || true
      if [[ -n "$PACKET_OUT" ]]; then
        printf 'packet-path=%s\n' "$PACKET_OUT" >> "$GITHUB_OUTPUT" || true
      fi
      if [[ "$BASELINE_WRITTEN" -eq 1 && -n "$BASELINE_OUT" ]]; then
        printf 'baseline-path=%s\n' "$BASELINE_OUT" >> "$GITHUB_OUTPUT" || true
      fi
    fi
  fi
}

cleanup() {
  publish_results
  rm -rf "$WORK_TMP" || true
}
trap cleanup EXIT

if ! command -v jq >/dev/null 2>&1; then
  echo "::error::jq is required to read base-branch .kineti/gate.json." >&2
  exit 2
fi

if [[ -z "$KINETI_BIN" || ! -x "$KINETI_BIN" ]]; then
  echo "::error::Resolved kineti executable is unavailable." >&2
  exit 2
fi

if [[ "$INPUT_ALLOW_POLICY_CHANGE" != "true" && "$INPUT_ALLOW_POLICY_CHANGE" != "false" ]]; then
  echo "::error::allow-policy-change must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_ALLOW_TEST_REDUCTION" != "true" && "$INPUT_ALLOW_TEST_REDUCTION" != "false" ]]; then
  echo "::error::allow-test-reduction must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_COMPARE_BASE" != "true" && "$INPUT_COMPARE_BASE" != "false" ]]; then
  echo "::error::compare-base must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_REQUIRE_PQC_SIGNATURES" != "true" && "$INPUT_REQUIRE_PQC_SIGNATURES" != "false" ]]; then
  echo "::error::require-pqc-signatures must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_WRITE_STEP_SUMMARY" != "true" && "$INPUT_WRITE_STEP_SUMMARY" != "false" ]]; then
  echo "::error::write-step-summary must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_RESOLVE_PR_OVERRIDES" != "true" && "$INPUT_RESOLVE_PR_OVERRIDES" != "false" ]]; then
  echo "::error::resolve-pr-overrides must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_LINEAR_RISK_SCORE" != "true" && "$INPUT_LINEAR_RISK_SCORE" != "false" ]]; then
  echo "::error::linear-risk-score must be 'true' or 'false'." >&2
  exit 2
fi
if [[ "$INPUT_RESOLVE_PR_OVERRIDES" != "true" ]]; then
  unset KINETI_GH_TOKEN
fi

for out_val in "$AUDIT_OUT" "$SUMMARY_OUT"; do
  if [[ -z "$out_val" || "$out_val" == -* || "$out_val" == *$'\n'* || "$out_val" == *$'\r'* ]]; then
    echo "::error::audit-out and summary-out must be nonempty paths without leading '-' or newlines." >&2
    exit 2
  fi
done
for opt_path in "$PACKET_OUT" "$INPUT_BASELINE" "$INPUT_TRUSTED_BASELINE_KEY" "$BASELINE_OUT"; do
  if [[ -n "$opt_path" && ( "$opt_path" == -* || "$opt_path" == *$'\n'* || "$opt_path" == *$'\r'* ) ]]; then
    echo "::error::Optional path inputs must not start with '-' or contain newlines." >&2
    exit 2
  fi
done
if [[ -n "$INPUT_BASELINE" && "$INPUT_COMPARE_BASE" == "true" ]]; then
  echo "::error::baseline and compare-base cannot be combined; choose one baseline source." >&2
  exit 2
fi
if [[ -n "$INPUT_TRUSTED_BASELINE_KEY" && -z "$INPUT_BASELINE" ]]; then
  echo "::error::trusted-baseline-key requires baseline input." >&2
  exit 2
fi

BASE_EXECUTED_ARGS=()
if [[ -n "$INPUT_BASE_EXECUTED" ]]; then
  if [[ "$INPUT_BASE_EXECUTED" == *$'\n'* || "$INPUT_BASE_EXECUTED" == *$'\r'* ]]; then
    echo "::error::base-executed must not contain newlines." >&2
    exit 2
  fi
  IFS=',' read -r -a RAW_BASE_EXECUTED <<< "$INPUT_BASE_EXECUTED"
  for raw_entry in "${RAW_BASE_EXECUTED[@]}"; do
    entry="${raw_entry#"${raw_entry%%[![:space:]]*}"}"
    entry="${entry%"${entry##*[![:space:]]}"}"
    if [[ -z "$entry" || "$entry" == -* ]]; then
      echo "::error::Invalid base-executed entry '$raw_entry'; expected comma-separated label=count pairs." >&2
      exit 2
    fi
    BASE_EXECUTED_ARGS+=(--base-executed "$entry")
  done
fi
OUTPUTS_SAFE=1

BASE_REF="$INPUT_BASE_REF"
if [[ -z "$BASE_REF" ]]; then
  if [[ -n "$GITHUB_PR_BASE_SHA" ]]; then
    BASE_REF="$GITHUB_PR_BASE_SHA"
  elif [[ -n "$GITHUB_BASE_REF_NAME" ]]; then
    BASE_REF="origin/$GITHUB_BASE_REF_NAME"
  else
    echo "::error::base-ref input is required when not running on a pull_request event." >&2
    exit 2
  fi
fi

HEAD_REF="${INPUT_HEAD_REF:-HEAD}"
for ref_val in "$BASE_REF" "$HEAD_REF"; do
  if [[ -z "$ref_val" || "$ref_val" == -* || "$ref_val" == *".."* || ! "$ref_val" =~ ^[A-Za-z0-9._/@^~-]+$ ]]; then
    echo "::error::Invalid git ref: $ref_val" >&2
    exit 2
  fi
done

if ! BASE_SHA="$(git rev-parse --verify "${BASE_REF}^{commit}" 2>/dev/null)"; then
  echo "::error::Unable to resolve base-ref '$BASE_REF'. Ensure actions/checkout fetches full history (fetch-depth: 0) or fetches the base commit." >&2
  exit 2
fi
if ! HEAD_SHA="$(git rev-parse --verify "${HEAD_REF}^{commit}" 2>/dev/null)"; then
  echo "::error::Unable to resolve head-ref '$HEAD_REF'." >&2
  exit 2
fi
WORKSPACE_HEAD_SHA="$(git rev-parse --verify "HEAD^{commit}" 2>/dev/null || true)"
if [[ "$WORKSPACE_HEAD_SHA" != "$HEAD_SHA" && ( "$GITHUB_EVENT_NAME" == "pull_request_review" || "$INPUT_RESOLVE_PR_OVERRIDES" == "true" ) ]]; then
  echo "::error::Checked-out HEAD ($WORKSPACE_HEAD_SHA) must match head-ref ($HEAD_SHA) for ${GITHUB_EVENT_NAME:-event} / resolve-pr-overrides. Pass 'ref: ${{ github.event.pull_request.head.sha }}' to actions/checkout." >&2
  exit 2
fi
if [[ "$GITHUB_EVENT_NAME" == "pull_request_review" ]]; then
  if [[ -z "${GITHUB_EVENT_PATH:-}" || ! -f "$GITHUB_EVENT_PATH" ]]; then
    echo "::error::GITHUB_EVENT_PATH is required on pull_request_review events." >&2
    exit 2
  fi
  REVIEW_EVENT_HEAD_SHA="$(jq -r '(.pull_request.head.sha // "") | if type == "string" then . else "" end' "$GITHUB_EVENT_PATH")"
  if [[ -z "$REVIEW_EVENT_HEAD_SHA" ]]; then
    echo "::error::pull_request_review payload missing pull_request.head.sha." >&2
    exit 2
  fi
  HEAD_SHA_LC="$(printf '%s' "$HEAD_SHA" | tr '[:upper:]' '[:lower:]')"
  EVENT_SHA_LC="$(printf '%s' "$REVIEW_EVENT_HEAD_SHA" | tr '[:upper:]' '[:lower:]')"
  if [[ "$HEAD_SHA_LC" != "$EVENT_SHA_LC" ]]; then
    echo "::error::pull_request_review defaults actions/checkout to the base branch. Pass 'ref: ${{ github.event.pull_request.head.sha }}' to actions/checkout (head-ref=$HEAD_SHA, pull_request.head.sha=$REVIEW_EVENT_HEAD_SHA)." >&2
    exit 2
  fi
fi

OVERRIDE_EVIDENCE_FILE=""
if [[ "$INPUT_RESOLVE_PR_OVERRIDES" == "true" ]]; then
  if [[ -z "${GITHUB_EVENT_PATH:-}" || ! -f "$GITHUB_EVENT_PATH" ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::GITHUB_EVENT_PATH is required when resolve-pr-overrides is 'true'." >&2
    exit 2
  fi
  if ! command -v curl >/dev/null 2>&1; then
    unset KINETI_GH_TOKEN
    echo "::error::curl is required when resolve-pr-overrides is 'true'." >&2
    exit 2
  fi
  PR_NUMBER="$(jq -r '(.pull_request.number // empty) | if (type == "number" and . > 0 and floor == .) then tostring else "" end' "$GITHUB_EVENT_PATH")"
  PR_AUTHOR="$(jq -r '(.pull_request.user.login // "") | if type == "string" then . else "" end' "$GITHUB_EVENT_PATH")"
  EVENT_HEAD_SHA="$(jq -r '(.pull_request.head.sha // "") | if type == "string" then . else "" end' "$GITHUB_EVENT_PATH")"
  if [[ -z "$PR_NUMBER" || -z "$PR_AUTHOR" || ! "$EVENT_HEAD_SHA" =~ ^[0-9a-fA-F]{40,64}$ ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::resolve-pr-overrides requires a pull_request event payload with pull_request.number, pull_request.user.login, and pull_request.head.sha." >&2
    exit 2
  fi
  HEAD_SHA_LC="$(printf '%s' "$HEAD_SHA" | tr '[:upper:]' '[:lower:]')"
  EVENT_SHA_LC="$(printf '%s' "$EVENT_HEAD_SHA" | tr '[:upper:]' '[:lower:]')"
  if [[ "$HEAD_SHA_LC" != "$EVENT_SHA_LC" ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::resolve-pr-overrides requires checking out pull_request.head.sha ('ref: ${{ github.event.pull_request.head.sha }}') so reviews bind to the tested commit ($HEAD_SHA != $EVENT_HEAD_SHA)." >&2
    exit 2
  fi
  if [[ -z "${GITHUB_REPOSITORY:-}" || ! "$GITHUB_REPOSITORY" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::Invalid or missing GITHUB_REPOSITORY for resolve-pr-overrides." >&2
    exit 2
  fi
  API_URL="${GITHUB_API_URL%/}"
  if [[ -z "$API_URL" || ! "$API_URL" =~ ^https://[A-Za-z0-9._:/-]+$ ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::GITHUB_API_URL must be a valid https:// URL when resolve-pr-overrides is 'true'." >&2
    exit 2
  fi
  if [[ -z "${KINETI_GH_TOKEN:-}" ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::github-token is required when resolve-pr-overrides is 'true'." >&2
    exit 2
  fi

  CURL_HDR="$WORK_TMP/gh-auth.cfg"
  (umask 077 && printf 'header = "Authorization: Bearer %s"\n' "$KINETI_GH_TOKEN" > "$CURL_HDR")
  unset KINETI_GH_TOKEN

  PAGES_FILE="$WORK_TMP/override-review-pages.json"
  : > "$PAGES_FILE"
  PAGE=1
  while true; do
    PAGE_OUT="$WORK_TMP/override-reviews-page-${PAGE}.json"
    if ! curl --proto '=https' --tlsv1.2 -fsSL \
      -K "$CURL_HDR" \
      -H "Accept: application/vnd.github+json" \
      -H "X-GitHub-Api-Version: 2022-11-28" \
      "${API_URL}/repos/${GITHUB_REPOSITORY}/pulls/${PR_NUMBER}/reviews?per_page=100&page=${PAGE}" \
      -o "$PAGE_OUT"; then
      rm -f "$CURL_HDR"
      echo "::error::Failed to fetch pull request reviews from GitHub REST API (fail-closed)." >&2
      exit 3
    fi
    if ! jq -e 'type == "array"' "$PAGE_OUT" >/dev/null 2>&1; then
      rm -f "$CURL_HDR"
      echo "::error::GitHub pull request reviews API returned a non-array payload." >&2
      exit 3
    fi
    cat "$PAGE_OUT" >> "$PAGES_FILE"
    printf '\n' >> "$PAGES_FILE"
    PAGE_COUNT="$(jq -r 'length' "$PAGE_OUT")"
    if [[ "$PAGE_COUNT" -lt 100 ]]; then
      break
    fi
    PAGE=$((PAGE + 1))
    if [[ "$PAGE" -gt 50 ]]; then
      rm -f "$CURL_HDR"
      echo "::error::Exceeded 50 pages fetching pull request reviews." >&2
      exit 3
    fi
  done
  rm -f "$CURL_HDR"

  OVERRIDE_EVIDENCE_FILE="$WORK_TMP/override-evidence.json"
  jq -s \
    --arg head_sha "$HEAD_SHA" \
    --arg pr_author "$PR_AUTHOR" \
    --argjson pr_number "$PR_NUMBER" \
    '{
      schema: "kineti-override-evidence-v1",
      pr_number: $pr_number,
      head_sha: $head_sha,
      pr_author: $pr_author,
      reviews: [
        (add // [])[] | {
          id: .id,
          reviewer: (.user.login // ""),
          state: (.state // ""),
          commit_id: (.commit_id // ""),
          submitted_at: (.submitted_at // null),
          body: (.body // "")
        }
      ]
    }' "$PAGES_FILE" > "$OVERRIDE_EVIDENCE_FILE"
fi
unset KINETI_GH_TOKEN

BASE_TREE_LINE="$(git ls-tree "$BASE_SHA" -- .kineti/gate.json)"
if [[ -z "$BASE_TREE_LINE" ]]; then
  echo "::error::Protected base commit $BASE_SHA is missing .kineti/gate.json." >&2
  exit 1
fi
if [[ "$BASE_TREE_LINE" == 120000\ * ]]; then
  echo "::error::Base-branch .kineti/gate.json must be a regular file, not a symlink." >&2
  exit 1
fi

BASE_GATE="$WORK_TMP/base-gate.json"
BASE_COMMANDS="$WORK_TMP/base-commands.json"
git show "${BASE_SHA}:.kineti/gate.json" > "$BASE_GATE"

if ! jq -e 'type == "object"' "$BASE_GATE" >/dev/null; then
  echo "::error::Base-branch .kineti/gate.json must be a JSON object." >&2
  exit 1
fi

jq -e '(.commands // {}) | if type == "object" then . else error("commands must be an object") end' \
  "$BASE_GATE" > "$BASE_COMMANDS"

MAX_AGE="$(jq -r '(.max_age_minutes // 240) | if (type == "number" and . >= 1 and . <= 5256000 and floor == .) then tostring else error("invalid max_age_minutes") end' "$BASE_GATE")"
REQUIRE_BASELINE="$(jq -r '(.require_baseline // false) | if type == "boolean" then tostring else error("invalid require_baseline") end' "$BASE_GATE")"

# Step 1: Preflight pr-check BEFORE executing any PR test commands (fail fast on policy/test tampering).
PREFLIGHT_CMD=(
  "$KINETI_BIN" pr-check
  --base-ref "$BASE_SHA"
  --head-ref "$HEAD_SHA"
  --max-age-min "$MAX_AGE"
  --audit-out "$AUDIT_OUT"
  --summary-out "$SUMMARY_OUT"
)
if [[ -n "$OVERRIDE_EVIDENCE_FILE" ]]; then
  PREFLIGHT_CMD+=(--override-evidence "$OVERRIDE_EVIDENCE_FILE")
fi
if [[ "$INPUT_LINEAR_RISK_SCORE" == "true" ]]; then
  PREFLIGHT_CMD+=(--linear-risk-score)
fi
if [[ "$INPUT_ALLOW_POLICY_CHANGE" == "true" ]]; then
  PREFLIGHT_CMD+=(--allow-policy-change)
fi
if [[ "$INPUT_ALLOW_TEST_REDUCTION" == "true" ]]; then
  PREFLIGHT_CMD+=(--allow-test-reduction)
fi
if [[ "$INPUT_REQUIRE_PQC_SIGNATURES" == "true" ]]; then
  PREFLIGHT_CMD+=(--require-pqc-signatures)
fi
PREFLIGHT_RC=0
PR_CHECK_RAN=1
"${PREFLIGHT_CMD[@]}" || PREFLIGHT_RC=$?
if [[ "$PREFLIGHT_RC" -ne 0 ]]; then
  VERDICT="blocked"
  exit "$PREFLIGHT_RC"
fi

jq -j '(.required_checks // []) | if type == "array" then .[] | if (type == "string" and length > 0) then . + "\u0000" else error("invalid required_checks entry") end else error("required_checks must be an array") end' \
  "$BASE_GATE" > "$WORK_TMP/checks.nul"

REQUIRED_CHECKS=()
while IFS= read -r -d '' label; do
  REQUIRED_CHECKS+=("$label")
done < "$WORK_TMP/checks.nul"

INIT_RC=0
if [[ ! -f ".kineti/state.json" ]]; then
  CODEX_HOME="$WORK_TMP/codex-home" "$KINETI_BIN" init --goal "CI PR verification" --apply >/dev/null || INIT_RC=$?
fi

TEST_RC=0
CI_RC=0
EVIDENCE_ARGS=()

if [[ "${#REQUIRED_CHECKS[@]}" -eq 0 ]]; then
  echo "::error::Base-branch .kineti/gate.json must declare at least one label in required_checks." >&2
  CI_RC=1
else
  for label in "${REQUIRED_CHECKS[@]}"; do
    EVIDENCE_ARGS+=(--require-evidence "$label")

    if ! jq -j --arg label "$label" '
      (.commands // {}) | if type == "object" then .[$label] else error("commands must be an object") end
      | if (type == "array" and length > 0) then
          .[] | if (type == "string") then . + "\u0000" else error("argv element must be string") end
        else
          error("missing command mapping for label " + $label)
        end
    ' "$BASE_GATE" > "$WORK_TMP/cmd.nul"; then
      echo "::error::Base-branch .kineti/gate.json missing valid commands[\"$label\"]." >&2
      if [[ "$TEST_RC" -eq 0 ]]; then TEST_RC=1; fi
      continue
    fi

    CMD_ARGV=()
    while IFS= read -r -d '' arg; do
      CMD_ARGV+=("$arg")
    done < "$WORK_TMP/cmd.nul"

    PARSER="$(jq -r --arg label "$label" '
      (.parsers // {}) | if type == "object" then (.[$label] // "auto") else error("parsers must be an object") end
      | if (type == "string" and length > 0) then . else error("invalid parser for " + $label) end
    ' "$BASE_GATE")"

    MIN_PASSED="$(jq -r --arg label "$label" '
      .min_passed
      | if . == null then ""
        elif type == "object" then
          (.[$label] | if . == null then "" elif (type == "number" and . >= 1 and floor == .) then tostring else error("invalid min_passed for " + $label) end)
        elif (type == "number" and . >= 1 and floor == .) then tostring
        else error("invalid min_passed")
        end
    ' "$BASE_GATE")"

    TIMEOUT="$(jq -r --arg label "$label" '
      ((.timeouts // {}) | if type == "object" then .[$label] else error("timeouts must be an object") end)
      // .timeout_seconds // 300
      | if (type == "number" and . >= 1 and . <= 86400 and floor == .) then tostring else error("invalid timeout") end
    ' "$BASE_GATE")"

    jq -j --arg label "$label" '
      (.required_tests // [])
      | if type == "array" then .
        elif type == "object" then
          (.[$label] // []) | if type == "string" then [.] else . end
        else
          error("required_tests must be an array or object")
        end
      | if type == "array" then
          .[] | if (type == "string" and length > 0) then . + "\u0000" else error("invalid required_tests entry") end
        else
          error("invalid required_tests entry for " + $label)
        end
    ' "$BASE_GATE" > "$WORK_TMP/tests.nul"

    REQ_TESTS=()
    while IFS= read -r -d '' test_path; do
      REQ_TESTS+=("$test_path")
    done < "$WORK_TMP/tests.nul"

    if [[ "${#REQ_TESTS[@]}" -eq 0 ]]; then
      echo "::error::Base-branch .kineti/gate.json must declare required_tests for label '$label'." >&2
      if [[ "$TEST_RC" -eq 0 ]]; then TEST_RC=1; fi
      continue
    fi

    jq -j --arg label "$label" '
      (.junit_reports // [])
      | if type == "string" then [.]
        elif type == "array" then .
        elif type == "object" then
          (.[$label] // []) | if type == "string" then [.] else . end
        else
          error("junit_reports must be a string, array, or object")
        end
      | if type == "array" then
          .[] | if (type == "string" and length > 0) then . + "\u0000" else error("invalid junit_reports entry") end
        else
          error("invalid junit_reports entry for " + $label)
        end
    ' "$BASE_GATE" > "$WORK_TMP/junit_reports.nul"

    JUNIT_REPORTS=()
    while IFS= read -r -d '' report_spec; do
      JUNIT_REPORTS+=("$report_spec")
    done < "$WORK_TMP/junit_reports.nul"

    if [[ "$INIT_RC" -eq 0 ]]; then
      RUN_CMD=("$KINETI_BIN" test run --label "$label" --parser "$PARSER" --timeout "$TIMEOUT")
      if [[ -n "$MIN_PASSED" ]]; then
        RUN_CMD+=(--min-passed "$MIN_PASSED")
      fi
      for test_path in "${REQ_TESTS[@]}"; do
        RUN_CMD+=(--required-test "$test_path")
      done
      if [[ "${#JUNIT_REPORTS[@]}" -gt 0 ]]; then
        for report_spec in "${JUNIT_REPORTS[@]}"; do
          RUN_CMD+=(--junit-report "$report_spec")
        done
      fi
      rc=0
      "${RUN_CMD[@]}" -- "${CMD_ARGV[@]}" || rc=$?
      if [[ "$rc" -ne 0 && "$TEST_RC" -eq 0 ]]; then
        TEST_RC="$rc"
      fi
    fi
  done

  if [[ "$INIT_RC" -eq 0 ]]; then
    # When compare-base is enabled, Step 4 (pr-check --require-ci --compare-base) enforces
    # all CI gates and measures the merge-base commit; otherwise enforce kineti ci here as well.
    if [[ "$INPUT_COMPARE_BASE" != "true" ]]; then
      CI_CMD=(
        "$KINETI_BIN" ci
        "${EVIDENCE_ARGS[@]}"
        --evidence-commands "$BASE_COMMANDS"
        --max-age-min "$MAX_AGE"
      )
      if [[ -n "$INPUT_BASELINE" ]]; then
        CI_CMD+=(--baseline "$INPUT_BASELINE")
      fi
      if [[ "${#BASE_EXECUTED_ARGS[@]}" -gt 0 ]]; then
        CI_CMD+=("${BASE_EXECUTED_ARGS[@]}")
      fi
      if [[ -n "$INPUT_TRUSTED_BASELINE_KEY" ]]; then
        CI_CMD+=(--trusted-baseline-key "$INPUT_TRUSTED_BASELINE_KEY")
      fi
      PREFLIGHT_TEST_REDUCTION_ALLOWED="$(jq -r '(.test_counts.test_reduction_allowed // false) | tostring' "$AUDIT_OUT" 2>/dev/null || echo false)"
      if [[ ( "$INPUT_ALLOW_TEST_REDUCTION" == "true" || "$PREFLIGHT_TEST_REDUCTION_ALLOWED" == "true" ) && ( -n "$INPUT_BASELINE" || "${#BASE_EXECUTED_ARGS[@]}" -gt 0 || "$REQUIRE_BASELINE" == "true" ) ]]; then
        CI_CMD+=(--allow-test-reduction)
      fi
      if [[ "$INPUT_REQUIRE_PQC_SIGNATURES" == "true" ]]; then
        CI_CMD+=(--require-pqc-signatures)
      fi
      "${CI_CMD[@]}" || CI_RC=$?
    fi
  else
    CI_RC="$INIT_RC"
  fi
fi

# Step 4: Final pr-check with --require-ci and --require-evidence so audit JSON and summary
# reflect the exact combined verdict (policy + tamper + base-policy evidence + baseline + CI gates).
PR_CMD=(
  "$KINETI_BIN" pr-check
  --base-ref "$BASE_SHA"
  --head-ref "$HEAD_SHA"
  --execution-profile ci
  --max-age-min "$MAX_AGE"
  --require-ci
  --audit-out "$AUDIT_OUT"
  --summary-out "$SUMMARY_OUT"
)
if [[ -n "$PACKET_OUT" ]]; then
  PR_CMD+=(--packet-out "$PACKET_OUT")
fi
if [[ -n "$INPUT_EXPLAINER" ]]; then
  PR_CMD+=(--explainer "$INPUT_EXPLAINER")
fi
if [[ "${#EVIDENCE_ARGS[@]}" -gt 0 ]]; then
  PR_CMD+=("${EVIDENCE_ARGS[@]}")
fi
if [[ -n "$INPUT_BASELINE" ]]; then
  PR_CMD+=(--baseline "$INPUT_BASELINE")
fi
if [[ "${#BASE_EXECUTED_ARGS[@]}" -gt 0 ]]; then
  PR_CMD+=("${BASE_EXECUTED_ARGS[@]}")
fi
if [[ "$INPUT_COMPARE_BASE" == "true" ]]; then
  PR_CMD+=(--compare-base)
fi
if [[ -n "$INPUT_TRUSTED_BASELINE_KEY" ]]; then
  PR_CMD+=(--trusted-baseline-key "$INPUT_TRUSTED_BASELINE_KEY")
fi
if [[ -n "$OVERRIDE_EVIDENCE_FILE" ]]; then
  PR_CMD+=(--override-evidence "$OVERRIDE_EVIDENCE_FILE")
fi
if [[ "$INPUT_LINEAR_RISK_SCORE" == "true" ]]; then
  PR_CMD+=(--linear-risk-score)
fi
if [[ "$INPUT_ALLOW_POLICY_CHANGE" == "true" ]]; then
  PR_CMD+=(--allow-policy-change)
fi
if [[ "$INPUT_ALLOW_TEST_REDUCTION" == "true" ]]; then
  PR_CMD+=(--allow-test-reduction)
fi
if [[ "$INPUT_REQUIRE_PQC_SIGNATURES" == "true" ]]; then
  PR_CMD+=(--require-pqc-signatures)
fi

PR_CHECK_RC=0
PR_CHECK_RAN=1
"${PR_CMD[@]}" || PR_CHECK_RC=$?

FINAL_RC=0
if [[ "$PR_CHECK_RC" -ne 0 ]]; then
  FINAL_RC="$PR_CHECK_RC"
elif [[ "$CI_RC" -ne 0 ]]; then
  FINAL_RC="$CI_RC"
elif [[ "$TEST_RC" -ne 0 ]]; then
  FINAL_RC="$TEST_RC"
elif [[ "$INIT_RC" -ne 0 ]]; then
  FINAL_RC="$INIT_RC"
fi

if [[ "$FINAL_RC" -eq 0 && -n "$BASELINE_OUT" ]]; then
  BASELINE_EXPORT_CMD=("$KINETI_BIN" test baseline --out "$BASELINE_OUT" --max-age-min "$MAX_AGE")
  for label in "${REQUIRED_CHECKS[@]}"; do
    BASELINE_EXPORT_CMD+=(--label "$label")
  done
  if [[ -n "$GITHUB_CURRENT_REF_NAME" ]]; then
    BASELINE_EXPORT_CMD+=(--ref "$GITHUB_CURRENT_REF_NAME")
  fi
  BASELINE_RC=0
  "${BASELINE_EXPORT_CMD[@]}" >/dev/null || BASELINE_RC=$?
  if [[ "$BASELINE_RC" -ne 0 ]]; then
    FINAL_RC="$BASELINE_RC"
  else
    BASELINE_WRITTEN=1
  fi
fi

if [[ "$FINAL_RC" -eq 0 ]]; then
  VERDICT="passed"
else
  VERDICT="blocked"
fi

exit "$FINAL_RC"
