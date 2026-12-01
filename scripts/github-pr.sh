#!/usr/bin/env bash
# Bring a pull request from the GitHub mirror into this checkout.
#
#     scripts/github-pr.sh <number>            look: fetch it and show what it changes
#     scripts/github-pr.sh <number> --merge    merge it into the branch it was opened against
#
# GitHub is a push mirror of Forgejo, so nothing can be merged there: the next
# mirror push would overwrite it. A pull request opened on GitHub, by a person
# or by Dependabot, is merged here instead and pushed to Forgejo, where CI
# runs. The mirror then carries the merge to GitHub, which sees the pull
# request's commits in its target branch and closes it as merged by itself.
# That only works for a real merge, which is why this never squashes or
# rebases.
#
# It never pushes. After a merge it prints the push command, so the push stays
# a decision: on any branch but main it starts a full build on our own
# runners, running whatever the pull request changed. For that reason a pull
# request that touches the workflows, the scripts or a build script is called
# out before anything is merged. Read those changes first.
#
# Needs gh, signed in to an account that can read the mirror, and a clean
# checkout of the branch the pull request targets, level with Forgejo.
# MIRROR_GITHUB_REPO names the mirror when it isn't the usual one.

set -euo pipefail

repo="${MIRROR_GITHUB_REPO:-richarvey/OmniMem}"

fail() {
    echo "github-pr: $*" >&2
    exit 1
}

number=""
merge=false
for arg in "$@"; do
    case "$arg" in
        --merge) merge=true ;;
        -h | --help)
            sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *[!0-9]* | "") fail "not a pull request number: $arg" ;;
        *) [ -z "$number" ] || fail "one pull request at a time"
           number="$arg" ;;
    esac
done
[ -n "$number" ] || fail "usage: $0 <number> [--merge]"

command -v gh >/dev/null || fail "gh isn't installed"
cd "$(git rev-parse --show-toplevel)"

field() {
    gh pr view "$number" --repo "$repo" --json "$1" --jq ".$1${2:-}"
}

state="$(field state)" || fail "couldn't read pull request #$number on $repo"
base="$(field baseRefName)"
head="$(field headRefOid)"
title="$(field title)"
author="$(field author .login)"

echo "#$number: $title"
echo "  by $author, into $base, $state"

[ "$state" = OPEN ] || fail "#$number is $state, so there is nothing to merge"

# The pull request's commits, straight from GitHub: no remote is added, and
# what arrives is checked against what GitHub says the pull request holds.
git fetch --quiet "https://github.com/$repo.git" "refs/pull/$number/head"
fetched="$(git rev-parse FETCH_HEAD)"
[ "$fetched" = "$head" ] ||
    fail "fetched $fetched but GitHub says #$number is at $head; try again"

git fetch --quiet origin "$base"
target="origin/$base"

echo
echo "Commits:"
git log --no-decorate --format='  %h %an: %s' "$target..$fetched"
echo
echo "Files:"
git diff --stat "$target...$fetched" | sed 's/^/ /'

# Anything here runs on our runners, or decides what does.
risky="$(git diff --name-only "$target...$fetched" |
    grep -E '^(\.forgejo/|\.github/|scripts/|ci/|packaging/|fuzz/|.*build\.rs$|.*\.sh$|rust-toolchain)' || true)"
if [ -n "$risky" ]; then
    echo
    echo "This changes files that run in CI or decide what does. Read them before merging:"
    echo "$risky" | sed 's/^/  /'
fi

if ! $merge; then
    echo
    echo "To read it:   git diff $target...$(git rev-parse --short "$fetched")"
    echo "To merge it:  $0 $number --merge"
    exit 0
fi

current="$(git symbolic-ref --quiet --short HEAD || true)"
[ "$current" = "$base" ] ||
    fail "#$number targets $base, but this checkout is on ${current:-no branch}. Check out $base first."
[ -z "$(git status --porcelain --untracked-files=no)" ] ||
    fail "this checkout has uncommitted changes"
[ "$(git rev-parse HEAD)" = "$(git rev-parse "$target")" ] ||
    fail "$base isn't level with Forgejo's. Pull or push first, so the merge is the only thing new."

echo
if ! git merge --no-ff --no-edit \
    -m "Merge GitHub pull request #$number: $title" \
    -m "From $author. https://github.com/$repo/pull/$number" \
    "$fetched"; then
    echo >&2
    fail "the merge has conflicts. Resolve them and commit, or run: git merge --abort"
fi

echo
echo "Merged #$number into $base, not pushed. Run the tests you want, then:"
echo "  git push origin $base"
echo "GitHub closes #$number as merged once the mirror has carried that push across."
if [ "$base" = main ]; then
    echo "On main only the coverage and security checks run for this push; no packages are built."
fi
