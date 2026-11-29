#!/usr/bin/env bash
# Offline regression using a one-time release signer in a disposable repository.
set -euo pipefail
verify=$(cd "$(dirname "$0")" && pwd)/verify-release-tag.sh
tmp=$(mktemp -d)
trap 'cd / && rm -r "$tmp"' EXIT
cd "$tmp"
git init -q
git config user.name 'Release fixture'
git config user.email fixture@example.invalid
git config commit.gpgsign false
printf '1.2.3\n' > VERSION
git add VERSION
git commit -qm fixture
ssh-keygen -q -t ed25519 -N '' -f signer
export CONJET_RELEASE_SSH_KEY
CONJET_RELEASE_SSH_KEY=$(cut -d' ' -f1,2 signer.pub)
commit=$(git rev-parse HEAD)
echo fixture > image
digest=$(shasum -a 256 < image | cut -d' ' -f1)
printf 'commit %s\nsha256 %s\n' "$commit" "$digest" |
  git -c gpg.format=ssh -c user.signingKey="$tmp/signer" tag -s conjet-v1.2.3 -F -
[[ $("$verify" 1.2.3 image) == "$digest" ]]
echo substitute > substitute
if "$verify" 1.2.3 substitute; then exit 1; fi
ssh-keygen -q -t ed25519 -N '' -f other
CONJET_RELEASE_SSH_KEY=$(cut -d' ' -f1,2 other.pub)
if "$verify" 1.2.3 image; then exit 1; fi
