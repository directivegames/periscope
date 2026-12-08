#!/usr/bin/env bash
# Fails unless $1 (a tag without its leading "v") equals the version in
# [workspace.package] of Cargo.toml and CHANGELOG.md has notes for it.
set -euo pipefail
want="$1"
have="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
if [[ "$want" != "$have" ]]; then
    echo "::error::tag v$want does not match version $have in Cargo.toml" >&2
    exit 1
fi
bash "$(dirname "$0")/release-notes.sh" "$have" > /dev/null
echo "version $have, with release notes"
