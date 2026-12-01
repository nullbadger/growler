#!/bin/sh
# Tag and create the GitHub release. Called by neomake release:github.
# Usage: release-github.sh <version> <true|false>
set -eu

version="${1:?version}"
dry="${2:?dry}"

if [ "$dry" != "true" ] && [ "$dry" != "false" ]; then
  echo "argument dry must be \"true\" or \"false\"" >&2
  exit 1
fi

mkdir -p ./.release/temp/github
notes=./.release/temp/github/README.md
cat > "$notes" <<EOF
## Growler ${version}

Alpha. One process. Loopback only. The JavaScript client is not published.

\`\`\`sh
cargo add growler
\`\`\`

Default features are \`server\` and \`macros\`. \`exec\` is available on its own. One package.
EOF

if [ "$dry" = "true" ]; then
  echo "Dry run: not tagging or creating the GitHub release for ${version}"
  echo "-----"
  cat "$notes"
  exit 0
fi

if ! gh auth status >/dev/null 2>&1; then
  echo "You need to login: gh auth login" >&2
  exit 1
fi

branch=$(git rev-parse --abbrev-ref HEAD)
if [ "$branch" = "HEAD" ]; then
  echo "detached HEAD. Check out the branch to tag." >&2
  exit 1
fi

export GIT_TERMINAL_PROMPT=0
export GH_PROMPT_DISABLED=1
git tag -m "Release ${version}" "release/v${version}"
git push origin "release/v${version}"
gh release create "release/v${version}" --latest --target="$branch" --title="Release ${version}" --notes-file "$notes"
