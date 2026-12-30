#!/usr/bin/env bash
# Checks that this version generates exactly the same layouts, scores and magic rules as another
# checkout, for the same seeds.
#
# Usage: oxeylyzer-bench/verify-magic.sh <reference checkout> <language data> <normal layout> [seeds]
# Both checkouts must be built with `cargo build --release -p oxeylyzer-bench`. The language data
# must include context n-grams.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
reference=$(cd "$1" && pwd)
data=$2
normal=$3
seeds=${4:-64}
magic=$repo/oxeylyzer-core/static/layouts/opal.dof
out=$(mktemp -d)
config=$out/config.toml
failed=0

# Older versions need `max_finger_use`, and don't have the weights that replaced it or `skbs`
{
    sed -e '/^\[weights.\(off_home\|bottom_row\)\]/,/^$/ s/= .*/= 0/' -e 's/^skbs = .*/skbs = 0/' \
        "$repo/config.toml"
    printf '\n[weights.max_finger_use]\npenalty = 0\n'
    printf '%s = 0\n' pinky ring middle index thumb
} > "$config"

check() {
    local name=$1
    shift
    for version in reference repo; do
        "${!version}/target/release/magic" "$@" --config "$config" \
            > "$out/$version" 2> "$out/$version.time"
    done
    if [ -s "$out/repo" ] && cmp -s "$out/reference" "$out/repo"; then
        echo "same       $name ($(wc -l < "$out/repo") layouts)"
    else
        echo "DIFFERENT  $name, see $out"
        failed=1
        exit 1
    fi
}

# Older versions don't take the most frequent trigrams for normal layouts, so count all of them
config=$out/all_trigrams.toml
sed 's/^trigram_precision.*/trigram_precision = 1000000/' "$out/config.toml" > "$config"
check "normal, ils" ils "$data" "$normal" -n $((seeds * 4)) --rounds 25
check "normal, hill" hill "$data" "$normal" -n $((seeds * 16))
check "normal, pins" ils "$data" "$normal" -n "$seeds" --rounds 25 --pins 0,5,10,11,12,13
config=$out/config.toml
check "fixed rules, ils" ils "$data" "$magic" -n $((seeds * 4)) --rounds 25
check "fixed rules, hill" hill "$data" "$magic" -n $((seeds * 16))
check "rule search" rules "$data" "$magic" -n $((seeds * 2))
check "rule search, pins" rules "$data" "$magic" -n "$seeds" -s 1000 --pins 2,10,11,12,13
check "rule search, few rules" rules "$data" "$magic" -n "$seeds" -s 2000 --max-rules 3
check "rule search, many rules" rules "$data" "$magic" -n "$seeds" -s 3000 --max-rules 40 --rounds 5
check "rule search, frequent updates" rules "$data" "$magic" -n "$seeds" -s 4000 \
    --swaps-per-update 3 --rounds 5
