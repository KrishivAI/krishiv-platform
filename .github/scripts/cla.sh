#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# The CLA check, run only by .github/workflows/cla.yml from the default branch with the krishiv-cla app's token
# (GH_TOKEN). Nothing here is read from a PR's tree: the commit authors come from the API, the signed accounts from
# the branch `cla-signatures` of this repository, the allow list from the default branch. Accounts are matched by
# id, never by login: a login can pass to another person after a rename. cla.sh status <pr> [sha] set the commit
# status `cla` on the PR's head (or on `sha`, a merge group) cla.sh sign <pr> <login> <url> record a signature in
# the signatures repository, rebuild the list, set status Needs REPO (owner/name) and SIGNATURES_REPO (owner/name of
# the private signatures repository). XTASK is the xtask binary, built by an earlier step without the token, so no
# build script runs while the token is in the environment.
set -euo pipefail

: "${REPO:?}" "${SIGNATURES_REPO:?}" "${GH_TOKEN:?}" "${XTASK:?}"
LIST_BRANCH=cla-signatures
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The signed accounts on the list branch (`{}` before the first signature), and that file's blob sha (empty when
# it does not exist yet) for a guarded rewrite.
signed_list() {
  gh api "repos/$REPO/contents/signed.json?ref=$LIST_BRANCH" --jq .content 2>/dev/null | base64 -d \
    || echo '{}'
}
signed_sha() {
  gh api "repos/$REPO/contents/signed.json?ref=$LIST_BRANCH" --jq .sha 2>/dev/null || true
}

# The verdict over the PR read into $work (pr.json, commits.json) and the list in $work/signed.json: sets `state`
# and `desc`.
verdict() {
  # The verdict prints its description on stdout either way; a list that cannot be read prints nothing.
  if desc=$($XTASK cla --pr "$work/pr.json" --commits "$work/commits.json" \
    --signed "$work/signed.json" --allow cla/allow-list.txt 2>/dev/null); then
    state=success
  else
    state=failure
  fi
  desc="${desc:-the CLA check could not read its lists (see the cla workflow run)}"
}

post() {
  gh api "repos/$REPO/statuses/$1" -f state="$state" -f context=cla -f description="${desc:0:140}" \
    -f target_url="https://github.com/$REPO/blob/main/CONTRIBUTING.md#contributor-licence-agreement" >/dev/null
}

# The status `cla` for a PR, set on its head or, in the merge queue, on the merge group's commit (`target`). Every PR
# in a merge group passed `cla` on its own head to enter the queue; the group's commit gets the verdict of its PR
# read again, so a signature or commit change since then still counts. Runs are not queued (a queue would drop
# pending signature runs), so a run that read the list before a signature landed may post `failure` after the signing
# run posted `success`. A `failure` is therefore followed by a fresh read of the list, and posted again while the
# list keeps changing: any signature that landed before our post is seen by that read, and one that lands after it
# posts its own status after ours.
status() {
  local pr="$1" target="${2:-}" sha opener state desc round
  gh api "repos/$REPO/pulls/$pr" >"$work/pr.json"
  sha=$(jq -r .head.sha "$work/pr.json")
  opener=$(jq -r .user.login "$work/pr.json")
  target="${target:-$sha}"
  # At most 250 commits come back; the verdict fails a PR with more, or a list shorter than `pulls/{n}.commits`.
  gh api --paginate --slurp "repos/$REPO/pulls/$pr/commits" >"$work/commits.json"
  signed_list >"$work/signed.json"
  for round in 1 2 3 4 5; do
    verdict
    post "$target"
    [ "$state" = failure ] || break
    signed_list >"$work/signed.again.json"
    cmp -s "$work/signed.json" "$work/signed.again.json" && break
    mv "$work/signed.again.json" "$work/signed.json"
    echo "cla: the list changed while checking (round $round); checking again"
  done
  echo "cla: $state on $target (PR #$pr, opened by $opener): $desc"
}

# Writes `path` with `content_file` on `branch` of `repo`, as a new file when `sha` is empty, else only over the blob
# `sha` (GitHub refuses the write with 409 when the file changed since, or 422 when it was created since).
put_file() {
  local repo="$1" branch="$2" path="$3" content_file="$4" message="$5" sha="${6:-}"
  local args=(-X PUT "repos/$repo/contents/$path" -f message="$message" -f branch="$branch"
    -f content="$(base64 -w0 <"$content_file")")
  [ -n "$sha" ] && args+=(-f sha="$sha")
  gh api "${args[@]}" >/dev/null
}

# The individual records of the signatures repository, from the git tree (the contents API lists at most 1,000
# entries): `individual/<id>-<login>.json`, one per account id, the login as it was at signing.
records() {
  gh api "repos/$SIGNATURES_REPO/git/trees/main?recursive=1" >"$work/tree.json"
  if [ "$(jq -r .truncated "$work/tree.json")" != false ]; then
    echo "::error::the signatures tree is truncated; the list cannot be rebuilt" >&2
    return 1
  fi
  jq '[.tree[] | select(.type == "blob") | .path
       | capture("^individual/(?<id>[0-9]+)-(?<login>[A-Za-z0-9-]+)\\.json$")
       | {login: (.login | ascii_downcase), id: (.id | tonumber)}]' "$work/tree.json" >"$work/records.json"
  # A record whose name is not `individual/<id>-<login>.json` would drop out of the list without a word.
  local blobs listed
  blobs=$(jq '[.tree[] | select(.type == "blob" and (.path | test("^individual/.*\\.json$")))] | length' "$work/tree.json")
  listed=$(jq length "$work/records.json")
  if [ "$blobs" != "$listed" ]; then
    echo "::error::the signatures repository has $blobs individual records but only $listed are named individual/<id>-<login>.json" >&2
    return 1
  fi
  cat "$work/records.json"
}

# A signature: the record (its path is unique to the account id, so two signers never write the same file), then
# the list branch's signed.json rebuilt from every record. Without a queue, the rewrite is guarded instead: read the
# list's blob sha, then list the records, then write over that sha. A write that lands after our sha read makes ours
# fail (409), and we start again; one that landed before it was made after its own record, which our listing then
# holds. Corporate signers come from the hand-kept `corporate.json` ({company: [{login, id}]}).
sign() {
  local pr="$1" login="$2" id="$3" url="$4" attempt blob
  [[ "$id" =~ ^[0-9]+$ ]] || { echo "::error::no account id for $login"; exit 1; }
  # The record's name must be one `records` reads back (`individual/<id>-<[A-Za-z0-9-]+>.json`): an app's
  # `name[bot]` or a managed user's `name_org` would make every later `records` call fail (Fable fa3f2e4, nit 1).
  [[ "$login" =~ ^[A-Za-z0-9-]+$ ]] || {
    echo "::error::the login $login cannot sign here (only letters, digits and hyphens); ask a maintainer"
    exit 1
  }
  if ! gh api "repos/$REPO/branches/$LIST_BRANCH" >/dev/null 2>&1; then
    echo "::error::the branch $LIST_BRANCH does not exist (create it once from main; its ruleset lets only krishiv-cla push)"
    exit 1
  fi
  if records | jq -e --argjson id "$id" 'any(.id == $id)' >/dev/null; then
    echo "cla: $login (id $id) has signed already"
  else
    jq -n --arg login "$login" --argjson id "$id" --arg url "$url" --argjson pr "$pr" --arg repo "$REPO" \
      --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
      '{login: $login, id: $id, repository: $repo, pr: $pr, comment: $url, signed_at: $at, cla: "individual-v1"}' \
      >"$work/record.json"
    # The contents API refuses one of two writes that reach the branch at once (409), even of different files;
    # a second comment of the same signer racing this one fails with 422 and leaves the record there. So retry
    # while the record is not in the list.
    for attempt in 1 2 3 4 5 6; do
      if put_file "$SIGNATURES_REPO" main "individual/$id-${login,,}.json" "$work/record.json" \
        "Signature of $login (PR $REPO#$pr)"; then
        break
      fi
      if records | jq -e --argjson id "$id" 'any(.id == $id)' >/dev/null; then
        break
      fi
      if [ "$attempt" = 6 ]; then
        echo "::error::could not write the signature record of $login after 6 attempts; comment the sentence again"
        exit 1
      fi
      echo "cla: the record write was refused (attempt $attempt); retrying"
      sleep $((attempt + RANDOM % 4))
    done
  fi
  for attempt in 1 2 3 4 5 6; do
    blob=$(signed_sha)
    records >"$work/individual.json"
    (gh api "repos/$SIGNATURES_REPO/contents/corporate.json" --jq .content 2>/dev/null | base64 -d) \
      >"$work/corporate.json" || echo '{}' >"$work/corporate.json"
    jq -n --slurpfile i "$work/individual.json" --slurpfile c "$work/corporate.json" \
      '{individual: $i[0], corporate: ($c[0] // {})}' >"$work/signed.json"
    if put_file "$REPO" "$LIST_BRANCH" signed.json "$work/signed.json" "Signed accounts after $login (PR #$pr)" \
      "$blob"; then
      status "$pr"
      return
    fi
    echo "cla: signed.json changed under us (attempt $attempt); rebuilding"
    sleep $((attempt + RANDOM % 4))
  done
  echo "::error::could not rewrite signed.json after 6 attempts; comment the sentence again"
  exit 1
}

case "${1:-}" in
  status) status "${2:?pr}" "${3:-}" ;;
  sign) sign "${2:?pr}" "${3:?login}" "${4:?account id}" "${5:?comment url}" ;;
  *) echo "usage: cla.sh status <pr> [sha] | sign <pr> <login> <id> <url>" >&2; exit 2 ;;
esac
