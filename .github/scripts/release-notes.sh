#!/usr/bin/env bash
# Prints the notes for version $1 from CHANGELOG.md: the section under
# "## $1 (date)", up to the next "## " heading, without the heading.
# Lines wrapped inside a paragraph or list item are joined, since GitHub
# shows every newline of a release's notes as a line break. Fails if there
# is no such section or it is empty, so a release cannot go out without its
# notes.
set -euo pipefail
version="$1"
notes="$(awk -v v="$version" '
    /^## / { inside = ($2 == v); next }
    !inside { next }
    # A line that continues the paragraph or item above: join it on.
    /^ *[^ #|-]/ && prev != "" && line != "" {
        sub(/^ +/, "")
        line = line " " $0
        prev = $0
        next
    }
    {
        if (started) print line
        line = $0; prev = $0; started = 1
    }
    END { if (started) print line }
' CHANGELOG.md | sed -e '/./,$!d')"
if [[ -z "${notes//[$'\n\t ']/}" ]]; then
    echo "::error::CHANGELOG.md has no notes for $version (add a \"## $version (date)\" section)" >&2
    exit 1
fi
printf '%s\n' "$notes"
