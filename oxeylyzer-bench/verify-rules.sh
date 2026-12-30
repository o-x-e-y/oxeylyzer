#!/usr/bin/env bash
# Like verify-magic.sh, but for searching adaptive swaps and for chiral keys.
#
# Usage: oxeylyzer-bench/verify-rules.sh <swaps reference> <chiral reference> <language data> [seeds]
# The references are checkouts of the commits that added each of them, see the notes in docs. All
# checkouts must be built with `cargo build --release -p oxeylyzer-bench`.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
swaps=$(cd "$1" && pwd)
chiral=$(cd "$2" && pwd)
data=$3
seeds=${4:-32}
layouts=$repo/oxeylyzer-core/static/layouts
out=$(mktemp -d)
config=$out/config.toml

# Older versions need `max_finger_use`, and don't have the weights that replaced it or `skbs`
{
    sed -e '/^\[weights.\(off_home\|bottom_row\)\]/,/^$/ s/= .*/= 0/' -e 's/^skbs = .*/skbs = 0/' \
        "$repo/config.toml"
    printf '\n[weights.max_finger_use]\npenalty = 0\n'
    printf '%s = 0\n' pinky ring middle index thumb
} > "$config"

check() {
    local name=$1 reference=$2
    shift 2
    "$reference/target/release/magic" "$@" --config "$config" > "$out/reference" 2> /dev/null
    "$repo/target/release/magic" "$@" --config "$config" > "$out/repo" 2> /dev/null
    if [ -s "$out/repo" ] && cmp -s "$out/reference" "$out/repo"; then
        echo "same       $name ($(wc -l < "$out/repo") layouts)"
    else
        echo "DIFFERENT  $name, see $out"
        exit 1
    fi
}

opal=$layouts/opal_adaptive.dof
neon=$layouts/neon.dof
check "fixed swaps, ils" "$swaps" ils "$data" "$opal" -n $((seeds * 8)) --rounds 25
check "fixed swaps, rule search" "$swaps" rules "$data" "$opal" -n "$seeds" -s 1000
check "swap search" "$swaps" swaps "$data" "$opal" -n "$seeds" -s 2000
check "swap and rule search" "$swaps" both "$data" "$opal" -n "$seeds" -s 3000
check "swap and rule search, pins" "$swaps" both "$data" "$opal" -n "$seeds" -s 4000 \
    --pins 2,10,11,12,13 --max-swaps 2 --max-rules 3
check "swap and rule search, many" "$swaps" both "$data" "$opal" -n $((seeds / 4)) -s 5000 \
    --max-swaps 12 --max-rules 20 --rounds 5
check "chiral" "$chiral" fixed "$data" "$neon" -n $((seeds * 4)) -s 6000
check "chiral, pins" "$chiral" fixed "$data" "$neon" -n $((seeds * 2)) -s 7000 --pins 0,9,33,34
check "chiral, swap search" "$chiral" swaps "$data" "$neon" -n "$seeds" -s 8000
