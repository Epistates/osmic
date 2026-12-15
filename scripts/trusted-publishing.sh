#!/usr/bin/env bash
# Trust Epistates/osmic's release workflow to publish every crate of the
# workspace (see RELEASING.md). Needs CRATES_IO_TOKEN: a crates.io API token
# with the `trusted-publishing` scope, from an owner of the crates. Crates that
# already trust the workflow are left alone.
set -euo pipefail

: "${CRATES_IO_TOKEN:?set CRATES_IO_TOKEN to a crates.io token with the trusted-publishing scope}"
OWNER=Epistates
REPO=osmic
WORKFLOW=release.yml
ENVIRONMENT=release
API=https://crates.io/api/v1/trusted_publishing/github_configs
UA="osmic-release-setup"

cd "$(dirname "$0")/.."
mapfile -t CRATES < <(cargo metadata --no-deps --format-version 1 \
  | jq -r '.packages[] | select(.publish != []) | .name')

failed=0
for crate in "${CRATES[@]}"; do
  existing="$(curl -fsS -A "$UA" -H "Authorization: ${CRATES_IO_TOKEN}" \
    "${API}?crate=${crate}" \
    | jq --arg o "$OWNER" --arg r "$REPO" --arg w "$WORKFLOW" --arg e "$ENVIRONMENT" \
      '[.github_configs[] | select(.repository_owner == $o and .repository_name == $r
        and .workflow_filename == $w and .environment == $e)] | length')"
  if [ "$existing" -gt 0 ]; then
    echo "${crate}: already trusted"
    continue
  fi
  body="$(jq -n --arg c "$crate" --arg o "$OWNER" --arg r "$REPO" --arg w "$WORKFLOW" --arg e "$ENVIRONMENT" \
    '{github_config: {crate: $c, repository_owner: $o, repository_name: $r, workflow_filename: $w, environment: $e}}')"
  if curl -fsS -A "$UA" -X POST -H "Authorization: ${CRATES_IO_TOKEN}" \
    -H "Content-Type: application/json" --data "$body" "$API" > /dev/null; then
    echo "${crate}: added"
  else
    echo "${crate}: FAILED" >&2
    failed=1
  fi
done
exit "$failed"
