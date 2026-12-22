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

if [[ -z "$KINETI_BIN" || ! -x "$KINETI_BIN" ]]; then
  echo "::error::Resolved kineti executable is unavailable." >&2
  exit 2
fi

for pair in \
  "allow-policy-change:$INPUT_ALLOW_POLICY_CHANGE" \
  "allow-test-reduction:$INPUT_ALLOW_TEST_REDUCTION" \
  "compare-base:$INPUT_COMPARE_BASE" \
  "require-pqc-signatures:$INPUT_REQUIRE_PQC_SIGNATURES" \
  "write-step-summary:$INPUT_WRITE_STEP_SUMMARY" \
  "resolve-pr-overrides:$INPUT_RESOLVE_PR_OVERRIDES" \
  "linear-risk-score:$INPUT_LINEAR_RISK_SCORE"; do
  key="${pair%%:*}"
  val="${pair#*:}"
  if [[ "$val" != "true" && "$val" != "false" ]]; then
    echo "::error::${key} must be 'true' or 'false'." >&2
    exit 2
  fi
done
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
EVENT_NAME="${GITHUB_EVENT_NAME:-}"
if [[ "$WORKSPACE_HEAD_SHA" != "$HEAD_SHA" && ( "$EVENT_NAME" == "pull_request_review" || "$INPUT_RESOLVE_PR_OVERRIDES" == "true" ) ]]; then
  echo "::error::Checked-out HEAD ($WORKSPACE_HEAD_SHA) must match head-ref ($HEAD_SHA) for ${EVENT_NAME:-event} / resolve-pr-overrides. Pass 'ref: \${{ github.event.pull_request.head.sha }}' to actions/checkout." >&2
  exit 2
fi

OVERRIDE_EVIDENCE_FILE=""
if [[ "$EVENT_NAME" == "pull_request_review" || "$INPUT_RESOLVE_PR_OVERRIDES" == "true" ]]; then
  if ! command -v jq >/dev/null 2>&1; then
    unset KINETI_GH_TOKEN
    echo "::error::jq is required for pull_request_review / resolve-pr-overrides." >&2
    exit 2
  fi
  if [[ -z "${GITHUB_EVENT_PATH:-}" || ! -f "$GITHUB_EVENT_PATH" ]]; then
    unset KINETI_GH_TOKEN
    echo "::error::GITHUB_EVENT_PATH is required for ${EVENT_NAME:-event} / resolve-pr-overrides." >&2
    exit 2
  fi
  EVENT_NUL="$WORK_TMP/event.nul"
  if ! jq -j '
    [
      ((.pull_request.number // null) | if (type == "number" and . > 0 and floor == .) then tostring else "" end),
      ((.pull_request.user.login // "") | if type == "string" then . else "" end),
      ((.pull_request.head.sha // "") | if type == "string" then . else "" end)
    ] | map(. + "\u0000") | add
  ' "$GITHUB_EVENT_PATH" > "$EVENT_NUL"; then
    unset KINETI_GH_TOKEN
    echo "::error::Failed to parse GITHUB_EVENT_PATH JSON." >&2
    exit 2
  fi
  PR_NUMBER=""
  PR_AUTHOR=""
  EVENT_HEAD_SHA=""
  {
    IFS= read -r -d '' PR_NUMBER || true
    IFS= read -r -d '' PR_AUTHOR || true
    IFS= read -r -d '' EVENT_HEAD_SHA || true
  } < "$EVENT_NUL"

  HEAD_SHA_LC="${HEAD_SHA,,}"
  EVENT_SHA_LC="${EVENT_HEAD_SHA,,}"
  if [[ "$EVENT_NAME" == "pull_request_review" ]]; then
    if [[ -z "$EVENT_HEAD_SHA" ]]; then
      unset KINETI_GH_TOKEN
      echo "::error::pull_request_review payload missing pull_request.head.sha." >&2
      exit 2
    fi
    if [[ "$HEAD_SHA_LC" != "$EVENT_SHA_LC" ]]; then
      unset KINETI_GH_TOKEN
      echo "::error::pull_request_review defaults actions/checkout to the base branch. Pass 'ref: \${{ github.event.pull_request.head.sha }}' to actions/checkout (head-ref=$HEAD_SHA, pull_request.head.sha=$EVENT_HEAD_SHA)." >&2
      exit 2
    fi
  fi

  if [[ "$INPUT_RESOLVE_PR_OVERRIDES" == "true" ]]; then
    if ! command -v curl >/dev/null 2>&1; then
      unset KINETI_GH_TOKEN
      echo "::error::curl is required when resolve-pr-overrides is 'true'." >&2
      exit 2
    fi
    if [[ -z "$PR_NUMBER" || -z "$PR_AUTHOR" || ! "$EVENT_HEAD_SHA" =~ ^[0-9a-fA-F]{40,64}$ ]]; then
      unset KINETI_GH_TOKEN
      echo "::error::resolve-pr-overrides requires a pull_request event payload with pull_request.number, pull_request.user.login, and pull_request.head.sha." >&2
      exit 2
    fi
    if [[ "$HEAD_SHA_LC" != "$EVENT_SHA_LC" ]]; then
      unset KINETI_GH_TOKEN
      echo "::error::resolve-pr-overrides requires checking out pull_request.head.sha ('ref: \${{ github.event.pull_request.head.sha }}') so reviews bind to the tested commit ($HEAD_SHA != $EVENT_HEAD_SHA)." >&2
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
      if ! PAGE_COUNT="$(jq -r 'if type == "array" then length else error("non-array") end' "$PAGE_OUT" 2>/dev/null)"; then
        rm -f "$CURL_HDR"
        echo "::error::GitHub pull request reviews API returned a non-array payload." >&2
        exit 3
      fi
      cat "$PAGE_OUT" >> "$PAGES_FILE"
      printf '\n' >> "$PAGES_FILE"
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
fi
unset KINETI_GH_TOKEN

PR_CMD=(
  "$KINETI_BIN" pr-check
  --base-ref "$BASE_SHA"
  --head-ref "$HEAD_SHA"
  --run
  --fail-fast
  --require-explicit-tests
  --execution-profile ci
  --require-ci
  --bootstrap-ci-state-goal "CI PR verification"
  --audit-out "$AUDIT_OUT"
  --summary-out "$SUMMARY_OUT"
)
if [[ "$EVENT_NAME" != "pull_request_review" && "$INPUT_RESOLVE_PR_OVERRIDES" != "true" ]]; then
  PR_CMD+=(--allow-ci-merge-checkout)
fi
[[ -n "$PACKET_OUT" ]] && PR_CMD+=(--packet-out "$PACKET_OUT")
[[ -n "$INPUT_EXPLAINER" ]] && PR_CMD+=(--explainer "$INPUT_EXPLAINER")
[[ -n "$INPUT_BASELINE" ]] && PR_CMD+=(--baseline "$INPUT_BASELINE")
if [[ "${#BASE_EXECUTED_ARGS[@]}" -gt 0 ]]; then
  PR_CMD+=("${BASE_EXECUTED_ARGS[@]}")
fi
[[ "$INPUT_COMPARE_BASE" == "true" ]] && PR_CMD+=(--compare-base)
[[ -n "$INPUT_TRUSTED_BASELINE_KEY" ]] && PR_CMD+=(--trusted-baseline-key "$INPUT_TRUSTED_BASELINE_KEY")
[[ -n "$OVERRIDE_EVIDENCE_FILE" ]] && PR_CMD+=(--override-evidence "$OVERRIDE_EVIDENCE_FILE")
[[ "$INPUT_LINEAR_RISK_SCORE" == "true" ]] && PR_CMD+=(--linear-risk-score)
[[ "$INPUT_ALLOW_POLICY_CHANGE" == "true" ]] && PR_CMD+=(--allow-policy-change)
[[ "$INPUT_ALLOW_TEST_REDUCTION" == "true" ]] && PR_CMD+=(--allow-test-reduction)
[[ "$INPUT_REQUIRE_PQC_SIGNATURES" == "true" ]] && PR_CMD+=(--require-pqc-signatures)
if [[ -n "$BASELINE_OUT" ]]; then
  PR_CMD+=(--baseline-out "$BASELINE_OUT")
  [[ -n "${GITHUB_CURRENT_REF_NAME:-}" ]] && PR_CMD+=(--baseline-ref "$GITHUB_CURRENT_REF_NAME")
fi

FINAL_RC=0
PR_CHECK_RAN=1
"${PR_CMD[@]}" || FINAL_RC=$?
if [[ "$FINAL_RC" -eq 0 ]]; then
  if [[ -n "$BASELINE_OUT" && -f "$BASELINE_OUT" ]]; then
    BASELINE_WRITTEN=1
  fi
  VERDICT="passed"
else
  VERDICT="blocked"
fi
exit "$FINAL_RC"
