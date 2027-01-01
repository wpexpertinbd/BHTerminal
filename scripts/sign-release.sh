#!/usr/bin/env bash
#
# Signs a release's installers, so the in-app updater accepts them.
#
# CI builds the installers and leaves the release as a DRAFT. The signing key
# never goes to GitHub: this runs on the publisher's computer, and the release
# is published by hand afterwards. A published release without signatures is
# not broken, but the app then only offers its page, not "Install".
#
# The installers are not downloaded. A signature covers a file's name and its
# SHA-256; each build job records the sums of what it built, and GitHub reports
# the SHA-256 of every file on the draft. Both have to agree before anything is
# signed, so a file swapped on the release page after the build is caught.
#
# Usage: scripts/sign-release.sh vX.Y.Z

set -euo pipefail

TAG=${1:?usage: scripts/sign-release.sh vX.Y.Z}
REPO=wpexpertinbd/BHTerminal
KEY=${BH_UPDATE_KEY:-$HOME/.bh-release/update-signing.key}
HERE=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "sign-release: $*" >&2; exit 1; }

[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "the tag must look like v2.1.0"
VER=${TAG#v}
[ -f "$KEY" ] || die "the signing key is not at $KEY"

# Everything a release ships. A missing one stops the run: signing what is
# there would publish a release that some computers cannot update to.
FILES=(
  "BHTerminal-$VER-1.aarch64.rpm"
  "BHTerminal-$VER-1.x86_64.rpm"
  "BHTerminal-$VER-universal.pkg"
  "BHTerminal_${VER}_aarch64.dmg"
  "BHTerminal_${VER}_amd64.deb"
  "BHTerminal_${VER}_arm64-setup.exe"
  "BHTerminal_${VER}_arm64.deb"
  "BHTerminal_${VER}_x64-setup.exe"
  "BHTerminal_${VER}_x64.dmg"
)

draft() { [ "$(gh release view "$TAG" --repo "$REPO" --json isDraft -q .isDraft)" = true ]; }
draft || die "$TAG is not a draft release"

# ---- the run that built exactly this tag ----
SHA=$(gh api "repos/$REPO/commits/$TAG" -q .sha)
[ "$(git -C "$HERE" rev-parse "$TAG^{commit}")" = "$SHA" ] || die "$TAG here and on GitHub are different commits"
# The newest one, started by the tag or by hand; its files are on the draft.
read -r RUN STATUS < <(gh run list --repo "$REPO" --workflow release.yml --branch "$TAG" \
  --json databaseId,headSha,status -q "[.[] | select(.headSha == \"$SHA\")][0] | \"\(.databaseId) \(.status)\"") || true
[[ "${RUN:-}" =~ ^[0-9]+$ ]] || die "no release build for $TAG"
[ "$STATUS" = completed ] || die "the release build for $TAG has not finished ($STATUS)"

WORK=$(mktemp -d)
trap 'rm -rf "${WORK:?}"' EXIT
mkdir "$WORK/runs" "$WORK/sigs"
gh run download "$RUN" --repo "$REPO" --pattern 'sums-*' --dir "$WORK/runs"
find "$WORK/runs" -type f -name SHA256SUMS -exec cat {} + | LC_ALL=C sort -k2 > "$WORK/SHA256SUMS"
[ "$(awk '{print $2}' "$WORK/SHA256SUMS")" = "$(printf '%s\n' "${FILES[@]}" | LC_ALL=C sort)" ] || {
  echo "built:" >&2; awk '{print "  " $2}' "$WORK/SHA256SUMS" >&2
  die "the build did not produce exactly the ${#FILES[@]} installers"
}

# ---- the draft must hold the very bytes that were built ----
same_files() {
  local assets name want got
  assets=$(gh release view "$TAG" --repo "$REPO" --json assets -q '.assets[] | "\(.name) \(.digest)"')
  while read -r want name; do
    got=$(awk -v n="$name" '$1 == n {print $2}' <<<"$assets")
    [ "$got" = "sha256:$want" ] || die "$name on the draft is not the file that was built (${got:-missing})"
  done < "$WORK/SHA256SUMS"
}
same_files
echo "==> the draft's ${#FILES[@]} installers are the ones run $RUN built"

# ---- sign, check with the app's own verifier, upload ----
sign() { (cd "$HERE" && cargo run -q --locked -p bhterm-core --example release_sign -- "$@"); }
sign sign-sums "$KEY" "$WORK/SHA256SUMS" "$WORK/sigs"
sign verify-sums "$WORK/SHA256SUMS" "$WORK/sigs"
draft || die "$TAG stopped being a draft; nothing was uploaded"
gh release upload "$TAG" --repo "$REPO" --clobber "$WORK"/sigs/*.sig
same_files
count=$(gh release view "$TAG" --repo "$REPO" --json assets -q '[.assets[] | select(.name | endswith(".sig"))] | length')
[ "$count" = "${#FILES[@]}" ] || die "$count signatures are on the draft, expected ${#FILES[@]}"

echo "==> signed. Check the draft, then publish it:"
echo "    gh release edit $TAG --repo $REPO --draft=false --latest"
echo "==> and, once it is up, remove the previous release and its tag:"
echo "    gh release delete <old tag> --repo $REPO --cleanup-tag --yes"
