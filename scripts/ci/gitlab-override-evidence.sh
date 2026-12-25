#!/usr/bin/env bash
# Translate GitLab Merge Request approvals and notes into `kineti-override-evidence-v1`.
#
# SECURITY REQUIREMENT:
#   Enable GitLab's "Reset approvals when new commits are pushed" (`reset_approvals_on_push`)
#   setting in your project so approvals in `approved_by[]` remain bound to the MR head SHA.
#   Kineti also enforces causal ordering by default: each override note's `created_at`
#   (`submitted_at`) must be valid RFC 3339 and >= the `head_sha` committer timestamp
#   (missing or pre-commit timestamps fail closed).
#
# Offline mode (zero network calls):
#   gitlab-override-evidence.sh --mr-json mr.json --approvals-json approvals.json --notes-json notes.json --out overrides.json
#
# Live GitLab CI mode:
#   Requires CI_API_V4_URL, CI_PROJECT_ID, CI_MERGE_REQUEST_IID, and GITLAB_TOKEN (or CI_JOB_TOKEN).
#   gitlab-override-evidence.sh --out .kineti/override-evidence.json

set -euo pipefail

MR_JSON=""
APPROVALS_JSON=""
NOTES_JSON=""
OUT_PATH=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --mr-json) MR_JSON="${2:-}"; shift 2 ;;
    --approvals-json) APPROVALS_JSON="${2:-}"; shift 2 ;;
    --notes-json) NOTES_JSON="${2:-}"; shift 2 ;;
    --out) OUT_PATH="${2:-}"; shift 2 ;;
    -h|--help)
      echo "Usage: $0 [--mr-json <path> --approvals-json <path> --notes-json <path>] --out <path>"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [[ -z "$OUT_PATH" ]]; then
  echo "Missing required --out <path>" >&2
  exit 2
fi

WORK_DIR=""
cleanup() {
  if [[ -n "$WORK_DIR" && -d "$WORK_DIR" ]]; then
    rm -rf "$WORK_DIR"
  fi
}
trap cleanup EXIT

if [[ -n "$MR_JSON" || -n "$APPROVALS_JSON" || -n "$NOTES_JSON" ]]; then
  if [[ -z "$MR_JSON" || -z "$APPROVALS_JSON" || -z "$NOTES_JSON" ]]; then
    echo "Offline mode requires all three flags: --mr-json, --approvals-json, and --notes-json" >&2
    exit 2
  fi
else
  : "${CI_API_V4_URL:?CI_API_V4_URL is required in live mode}"
  : "${CI_PROJECT_ID:?CI_PROJECT_ID is required in live mode}"
  : "${CI_MERGE_REQUEST_IID:?CI_MERGE_REQUEST_IID is required in live mode}"
  WORK_DIR="$(mktemp -d)"
  BASE_URL="${CI_API_V4_URL%/}/projects/${CI_PROJECT_ID}/merge_requests/${CI_MERGE_REQUEST_IID}"
  if [[ -n "${GITLAB_TOKEN:-}" ]]; then
    AUTH_HEADER="PRIVATE-TOKEN: ${GITLAB_TOKEN}"
  elif [[ -n "${CI_JOB_TOKEN:-}" ]]; then
    AUTH_HEADER="JOB-TOKEN: ${CI_JOB_TOKEN}"
  else
    echo "GITLAB_TOKEN or CI_JOB_TOKEN is required in live mode" >&2
    exit 2
  fi
  MR_JSON="$WORK_DIR/mr.json"
  APPROVALS_JSON="$WORK_DIR/approvals.json"
  NOTES_JSON="$WORK_DIR/notes.json"
  curl --proto '=https' --tlsv1.2 -fsSL -H "$AUTH_HEADER" "$BASE_URL" -o "$MR_JSON"
  curl --proto '=https' --tlsv1.2 -fsSL -H "$AUTH_HEADER" "${BASE_URL}/approvals" -o "$APPROVALS_JSON"
  curl --proto '=https' --tlsv1.2 -fsSL -H "$AUTH_HEADER" "${BASE_URL}/notes?per_page=100" -o "$NOTES_JSON"
fi

mkdir -p "$(dirname "$OUT_PATH")"

jq -n \
  --slurpfile mr "$MR_JSON" \
  --slurpfile approvals "$APPROVALS_JSON" \
  --slurpfile notes "$NOTES_JSON" \
  '
  ($mr[0]) as $m
  | ($approvals[0]) as $a
  | ($notes[0]) as $n
  | ($m.sha // $m.diff_refs.head_sha // "") as $head_sha
  | ($m.author.username // "") as $author
  | ([$a.approved_by[]?.user.username | ascii_downcase]) as $approved_users
  | {
      schema: "kineti-override-evidence-v1",
      source: "gitlab_mr_approvals",
      head_sha: $head_sha,
      pr_author: $author,
      reset_approvals_on_push_required: true,
      reviews: [
        $n[]
        | select(.system != true)
        | (.author.username // "") as $user
        | select(($user | ascii_downcase) as $u | ($approved_users | index($u)) != null)
        | {
            id: (.id // 0),
            reviewer: $user,
            state: "APPROVED",
            commit_id: $head_sha,
            submitted_at: (.created_at // null),
            body: (.body // "")
          }
      ]
    }
  ' > "$OUT_PATH"
