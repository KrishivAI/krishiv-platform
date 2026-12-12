#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# The release's artifact digests (platform 0.1 security finding C-1). A job that uploads release files lists their
# SHA-256 (`emit`, as a job output); a job that downloads them compares the downloaded folder with that list before
# any other step (`verify`) and refuses a file whose digest differs, a file the list names that is missing, and a
# file the list does not name. The list is the job output of the job that made the files, so a job that ran
# between the upload and the download cannot change a file unseen.
#   artifact-digests.sh emit <dir>              prints one "<sha256>  <name>" line per file, sorted by name
#   artifact-digests.sh verify <dir> <expected> compares <dir> with the list (the text, not a file name)
set -euo pipefail

emit() {
  local dir="$1"
  [ -d "$dir" ] || { echo "::error::$dir is not a folder" >&2; return 1; }
  # Regular files directly in the folder only: no folder, link or device is a release file.
  if [ -n "$(find "$dir" -mindepth 1 \( -type d -o -type l -o ! -type f \) -print -quit)" ]; then
    echo "::error::$dir holds something that is not a regular file" >&2; return 1
  fi
  [ -n "$(find "$dir" -mindepth 1 -type f -print -quit)" ] || { echo "::error::$dir holds no file" >&2; return 1; }
  (cd "$dir" && LC_ALL=C find . -mindepth 1 -type f -printf '%P\0' | LC_ALL=C sort -z | xargs -0 sha256sum --)
}

verify() {
  local dir="$1" expected="$2" actual
  [ -n "$expected" ] || { echo "::error::no expected digests for $dir: the job that made the files gave none" >&2; return 1; }
  actual="$(emit "$dir")"
  if [ "$actual" = "$expected" ]; then
    echo "$(printf '%s\n' "$actual" | wc -l) files in $dir match their digests"
    return 0
  fi
  echo "::error::the files in $dir are not the files that were uploaded" >&2
  diff <(printf '%s\n' "$expected") <(printf '%s\n' "$actual") >&2 || true
  return 1
}

case "${1:-}" in
  emit) [ $# -eq 2 ] || { echo "usage: $0 emit <dir>" >&2; exit 2; }; emit "$2" ;;
  verify) [ $# -eq 3 ] || { echo "usage: $0 verify <dir> <expected>" >&2; exit 2; }; verify "$2" "$3" ;;
  *) echo "usage: $0 emit <dir> | verify <dir> <expected>" >&2; exit 2 ;;
esac
