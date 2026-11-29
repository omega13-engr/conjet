#!/usr/bin/env bash
# Outputs the digest authorized by the release manager's signed SSH tag.
set -euo pipefail
version=${1:?version required}
dmg=${2:?DMG required}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
tag="conjet-v$version"
ref="refs/tags/$tag"
: "${CONJET_RELEASE_SSH_KEY:?set the trusted SSH public key}"
[[ $CONJET_RELEASE_SSH_KEY =~ ^ssh-ed25519\ [A-Za-z0-9+/=]+$ ]]
signers=$(mktemp)
trap 'rm -f "$signers"' EXIT
printf 'conjet-release %s\n' "$CONJET_RELEASE_SSH_KEY" > "$signers"
git -c gpg.format=ssh -c gpg.ssh.allowedSignersFile="$signers" verify-tag "$ref" >&2
commit=$(git rev-parse "$ref^{commit}")
git merge-base --is-ancestor "$commit" HEAD
[[ $(git show "$commit:VERSION") == "$version" ]]
[[ $(git for-each-ref --format='%(tag)' "$ref") == "$tag" ]]
digest=$(shasum -a 256 < "$dmg" | awk '{print $1}')
expected=$(printf 'commit %s\nsha256 %s' "$commit" "$digest")
[[ $(git cat-file tag "$ref" | sed '1,/^$/d; /^-----BEGIN SSH SIGNATURE-----/,$d') == "$expected" ]] || {
  echo "Signed release record does not match source commit and DMG digest" >&2
  exit 1
}
echo "$digest"
