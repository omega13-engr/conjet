#!/usr/bin/env bash
# Retry only DiskImages exclusive-access failures. Never detach other images.
set -euo pipefail
log_dir="${1:?usage: create-dmg-image.sh LOG_DIR COMMAND [ARG...]}"
shift
mkdir -p "$log_dir"
for attempt in 1 2 3; do
  log="$log_dir/create-${attempt}.log"
  if LC_ALL=C "$@" >"$log" 2>&1; then
    cat "$log"
    exit 0
  else
    status=$?
  fi
  cat "$log" >&2
  # Preserve image/device state for diagnosis; this does not unmount anything.
  /usr/bin/hdiutil info >"$log_dir/images-${attempt}.log" 2>&1 || true
  if ! grep -Fq 'hdiutil: create failed - Resource busy' "$log" || [ "$attempt" -eq 3 ]; then
    exit "$status"
  fi
  echo "DiskImages resource busy; retrying create (attempt $((attempt + 1))/3)" >&2
  sleep "$attempt"
done
