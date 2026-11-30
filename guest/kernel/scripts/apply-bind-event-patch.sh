#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <kernel-source-directory> <kernel-version>" >&2
  exit 64
fi

source_dir="$1"
version="$2"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source_file="${source_dir}/fs/fuse/dev.c"
patch_file="${script_dir}/../patches/0002-native-bind-inode-events.patch"

if [ "${version}" != "6.12.86" ]; then
  echo "error: the Conjet native bind event patch must be reviewed for Linux ${version}" >&2
  exit 65
fi

if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "${source_file}" | awk '{print $1}')"
else
  actual="$(shasum -a 256 "${source_file}" | awk '{print $1}')"
fi
original=2aba4c9404f0ca8ed65c7a884e797e56ce16de96023de6c43be177dba72edc50
patched=1297f847d8c455a4f25e476bd9bef0df793852f2be2c64a6b73db2644652f8dd
if [ "${actual}" = "${patched}" ]; then
  exit 0
fi
if [ "${actual}" != "${original}" ]; then
  echo "error: unexpected dev.c content; refusing a fuzzy native bind event patch" >&2
  exit 65
fi

patch -d "${source_dir}" -p1 -F0 < "${patch_file}"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "${source_file}" | awk '{print $1}')"
else
  actual="$(shasum -a 256 "${source_file}" | awk '{print $1}')"
fi
if [ "${actual}" != "${patched}" ]; then
  echo "error: native bind event patch output checksum mismatch" >&2
  exit 65
fi
