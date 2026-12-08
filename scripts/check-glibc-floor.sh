#!/usr/bin/env bash
# Usage: check-glibc-floor.sh DIR FLOOR
# Fails unless every ELF file in DIR (sd-cli and its .so siblings) needs at
# most GLIBC_<FLOOR>. Fails closed: a missing objdump, or an sd-cli whose
# requirement cannot be read, is an error, never a pass.
set -euo pipefail
dir="${1:?usage: check-glibc-floor.sh DIR FLOOR}"
floor="${2:?usage: check-glibc-floor.sh DIR FLOOR}"

command -v objdump >/dev/null || { echo "ERROR: objdump not found (install binutils)" >&2; exit 1; }
[ -f "$dir/sd-cli" ] || { echo "ERROR: no sd-cli in $dir" >&2; exit 1; }

max_glibc() { objdump -T "$1" 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -1 || true; }
newer() { [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" = "$1" ] && [ "$1" != "$2" ]; }

cli="$(max_glibc "$dir/sd-cli")"
[ -n "$cli" ] || { echo "ERROR: could not read the GLIBC requirement of $dir/sd-cli" >&2; exit 1; }

worst="$cli"; worst_file="sd-cli"
for f in "$dir"/*.so*; do
  [ -f "$f" ] && [ ! -L "$f" ] || continue
  v="$(max_glibc "$f")"
  [ -n "$v" ] || continue
  if newer "$v" "$worst"; then worst="$v"; worst_file="$(basename "$f")"; fi
done

if newer "$worst" "$floor"; then
  echo "ERROR: $worst_file needs GLIBC_${worst}, above the floor ${floor}" >&2
  exit 1
fi
echo "   highest GLIBC needed: ${worst} (${worst_file})"
