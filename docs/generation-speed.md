# Generation speed

What was done on 2026-12-30 to make generating faster, after what is in [magic-keys.md](magic-keys.md#optimization),
[adaptive-swaps.md](adaptive-swaps.md) and [chiral-keys.md](chiral-keys.md). The same machine (Ryzen AI
Max+ 395, 32 threads), but with the `off_home` and `bottom_row` weights of `config.toml`.

## Results

Layouts per second in two runs of 30 s, old and new alternating, with the default settings of the REPL. For the same seeds every version
gives exactly the same layouts, rules, swaps and scores as commit 6704905.

| | 6704905 | now | |
|---|---|---|---|
| sturdy | 830 | 3911 | 4.7x |
| sturdy, `trigram_precision` 5000 | 265 | 2015 | 7.6x |
| opal, fixed rules | 839 | 3952 | 4.7x |
| opal, rules | 10.9 | 51.8 | 4.8x |
| opal, swaps | 8.1 | 29.0 | 3.6x |
| opal, rules and swaps | 7.5 | 28.0 | 3.8x |
| 31 keys, rules and swaps, `trigram_precision` 5000 | 3.7 | 21.8 | 5.9x |
| neon (chiral), fixed rules | 66.3 | 365 | 5.5x |
| neon (chiral), rules and swaps | 3.3 | 11.8 | 3.5x |

## How it works now

Normal generation (`swap_table.rs`):

- A swap changes the finger of at most two keys, so only trigrams with those are looked at again. For each
  key there is a score for being on every finger, and a correction for each pair of keys that is swapped.
- Everything is added up as `f64`. That's exact for integers up to 2^53, and SSE2 can't multiply 64-bit
  integers. `SwapTable::is_exact` refuses anything that could get larger than that, and those layouts are
  scored in the old way.
- When a climb gets to an arrangement that an earlier climb of the same layout already went through, it stops.
  It would end up in the same place, and that wasn't better than the best one.

Rule search (`magic_search.rs`):

- The corpus only has 47 different characters, so a table with the counts of all trigrams is small. What a rule
  does to the counts is added to a table of changes, for all trigrams with the same first two keys at the same
  time (`trigram_counts.rs`).
- Which trigrams count depends on the last one of the `trigram_precision` most frequent ones. Only those around
  that are kept in order. If that isn't enough, more of them are.
- The swap table is updated with only what a rule changes, instead of being made again.
- Pairs that are common enough to estimate come first in every table. The others are only updated at the end.
- At the end, all adaptive swaps after the same character are calculated together (`swap_gains.rs`).

## What limits it

Each core does almost 5 instructions per cycle for normal layouts and rule searches, which is close to what is
possible. More threads than cores hardly help. For rules and swaps a quarter of the cycles wait for memory and
about 12% are lost because it's hard to predict which trigrams matter.

With rules and swaps about 16% of the time is estimating, 24% calculating the exact gain of changes, 18% applying
them, 18% trying all swaps at the end and 10% choosing which swaps to try. No single part is large anymore.

## Tried without a gain

With the same results:

- Building for newer CPUs (`target-cpu=x86-64-v3` or `native`): 15-20% faster for normal layouts and 1-9% for
  the rest. Not done, since such a build doesn't run everywhere. It works by setting `RUSTFLAGS`.
- Reusing what a rule does to the counts when it's tried again with the same other rules. That only happens for
  35-43% of the changes, and 17-23% of those that are applied.
- Skipping swaps at the end that can't be better than removing the current one costs. A small change can make a
  trigram count or stop counting, and the limit that's needed to be sure about that is too high to skip much.
- Undoing changes from a log when going back to the best layout: 1-2% faster with rules, 3% slower for chiral keys.
- Finding out the score of a swap with chiral keys before making it: 12% slower, since most of them are kept.
- Estimating without checking indices, and with one loop instead of three for each pair: no difference or slower.
- Grouping the swaps to choose from by their second letter: 3% slower.
- A shorter way to add up trigrams that are far above the cutoff: no difference.
- One codegen unit, and aborting on panics: at most 1% and 3%.
- A `HashSet` for the arrangements that climbs went through: 4% slower than `visited.rs`.

With other results, so compared by the best scores in runs of 40-50 s for both searches with rules and swaps:

- 500 to 8000 rounds for each layout: about the same best scores. The default is still 1000.
- 4 to 16 short starts for each layout, and only continuing with the best one: the average layout is 1-2% better,
  but the best ones aren't.
- Continuing from a layout that is up to 2% worse at first: the average layout is 1% better, and the best ones
  about 0.1%.

## Checking

`verify-magic.sh` and `verify-rules.sh` compare with the older references. Those don't have the weights for being off
home or on the bottom row, so 35 other searches were compared with 6704905 for the same seeds, with those weights:
all algorithms and modes, with pins, different limits and `trigram_precision` 40, 1000, 5000 and unlimited. Also
normal generation for 268 existing layouts in 6 languages. Everything is the same.
