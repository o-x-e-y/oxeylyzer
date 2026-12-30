# Magic keys

Notes on how magic keys work in the analyzer and generator, why they work that way, what was tried
and how fast it is. Speeds are layouts per second on a Ryzen AI Max+ 395 with 32 threads, with
release builds, the shai corpus and `config.toml`.

## Behaviour

- A magic key's output depends on the previous output character. If a rule applies it is always
  used, so the key for a character is a function of that character and the one before it.
- Repeat is written as rules like `"e": "e"`.
- In the REPL magic keys show up as ★ (then ☆ ✦ ✧ ◆ ◇ ● ○). `*` also works in pins and swaps.
- `generate <layout> <count>` keeps the rules of the layout. `-r` searches for rules as well, with at
  most `-m` non-repeat rules (default 10). Repeats are free.

## Analysis

`Oxeylyzer::with_magic` rewrites the corpus counts into counts of pressed keys once per rule set,
with each magic key as an extra character. The scoring code doesn't know about magic keys.

The data file has three extra tables of `[p, a, q, c]`: `a` and `c` are 2, 3 or 4 characters apart, and
`p` and `q` are the characters right before them. That is exactly what decides which keys type `a` and
`c`, so nothing is approximated. For shai this is 2.14M entries. Stored as sorted gaps and counts in
base64, the file goes from 2.1 to 8.2 MB and loads in 15-21 ms instead of 4. Counting the 503 MB
corpus takes 3.5 s instead of 1.0.

Tests type monkeyracer key by key in the simplest way possible, and compare every table with n-grams
counted on the result. They are equal.

Regenerating shai gives the existing `shai.json` byte for byte, apart from the new tables. This does
depend on the CPU count: text is split into (CPUs - 1) chunks and skipgrams across a split are lost.
The existing file was made with 16.

## Decisions to check

- **`trigram_precision` is broken for normal layouts on `main`**, and fixed here. `AnalyzerData::new`
  took the first 1000 trigrams in hash map order instead of the most frequent ones. Those are 3.4%
  of all trigrams by frequency, the real top 1000 is 75.7%. Magic layouts always used the most
  frequent ones. Normal generation finds other layouts because of this, and makes about 25% fewer per
  second with the same rounds. The references don't have the fix, so `verify-magic.sh` compares normal
  layouts with every trigram counted, where the order doesn't matter.
- **`rank` and `generate` show a different number than before.** They left out stretches, so they never
  matched `analyze`. All three now show the score from `analyze`.
- `generate` shows and keeps each layout once. The search finds the best layout so often now that it could
  fill the whole top 10. There can be fewer results than `<count>` because of that.
- **Normal generation does 200 rounds instead of 25**, also with fixed rules. 25 was the best when that
  was 80 layouts per second. How often the best score is found in 30 s now:

  | Rounds | sturdy | opal, fixed rules | Layouts/s (sturdy) |
  |---|---|---|---|
  | 25 | 2263 | 224 | 5708 |
  | 100 | 5479 | 636 | 1635 |
  | 200 | 6879 | 840 | 835 |
  | 400 | 5664 | 878 | 423 |
  | 800 | 3684 | 872 | 212 |

  Sturdy with other seeds gives the same order. The default of 700 layouts takes about a second.
- After a shift press no rule applies: the cleaned corpus has shift as a character of its own, so the
  previous character of `B` in `aB` is shift and not `a`.
- Layouts with a rule that isn't one character to one character are refused when loading, so they
  don't show up in the REPL at all other than the error at startup.
- The rule search doesn't use characters that aren't on the layout, and doesn't type space with
  magic. A rule can come after space, if both the corpus and the layout have it.
- Two magic keys can't have the same rule. Loading gives an error.
- The rule search refuses layouts with two keys for the same character. The normal scoring isn't
  consistent for those either, on `main` as well: the finger for such a character depends on earlier
  swaps, and climbing can fail a debug assertion. 14 of 816 layouts have one.
- `data-files` only has the new tables for akl, bokmal, english, italian, monkeyracer, reddit and shai. Other
  languages need `load` for magic layouts, with the text of the corpus. Existing installs download the
  data again when `DATA_VERSION` is raised, which only replaces older versions of the same corpora and
  the `english` from before it was a [mix](mix-languages.md).
- The references don't have the rounding fix of #43, so some of their normal counts are one too low.
  Scores of normal layouts are up to 0.001% different because of that, so the normal checks of
  `verify-magic.sh` need a reference that has the fix. Magic tables were always exact.

## Rule search

Iterated local search like the normal generator: climb with swaps, update the rules, repeat until no
swap and no single rule change helps, then perturb and climb again. When all rules are in use it also
tries replacing one rule by one for another character. With more than one magic key it also tries to
move each rule to the others. It skips replacements for which the separate
effects of removing one and adding the other don't add up to an improvement, so unlike single changes
those aren't guaranteed to be exhausted.

Each search has its own counts. The effect of a change is computed exactly, including which trigrams
are among the `trigram_precision` most frequent ones afterwards.

### How often to update the rules

Compared by the best score in each tenth of a 40 s run, averaged, for Opal with 32 threads and three
sets of seeds. This says more than the best score of the whole run, which is mostly luck.

| Rounds | Rules updated | Rules tried | Best per tenth | Layouts/s |
|---|---|---|---|---|
| 25 | at each local optimum | all | 20.79e9 | 82 |
| 100 | at each local optimum | all | 21.08e9 | 26 |
| 400 | at each local optimum | all | 21.21e9 | 7.4 |
| 100 | every 3 swaps | all | 21.12e9 | 2.7 |
| 100 | every swap | used >= 0.03% | 21.08e9 | 2.2 |
| 200 | every 3 swaps | used >= 0.03% | 21.43e9 | 3.3 |
| 400 | at each local optimum | used >= 0.03% | 21.39e9 | 16 |
| 400 | at each local optimum | used >= 0.1% | 21.32e9 | 22 |
| 1000 | at each local optimum | used >= 0.1% | 21.28e9 | 9.5 |

(The first row is two sets of seeds.) Trying rules is what takes the most time, so now the search
first estimates the effect of all of them at once and only calculates it for the 8 that look best.
The estimates are off by 3-5% on average. That makes it possible to update rules more often. In runs
of 45 s, with two sets of seeds:

| Rounds | Rules updated | Rules tried | Best per tenth | Layouts/s |
|---|---|---|---|---|
| 400 | at each local optimum | used >= 0.03% | 21.41e9 | 18 |
| 1000 | at each local optimum | best 8 | 21.47e9 | 28 |
| 200 | every 3 swaps | best 8 | 21.60e9 | 25 |
| **400** | **every 3 swaps** | **best 8** | **21.62e9** | **14** |
| 1000 | every swap | best 8 | 21.51e9 | 1.5 |

(The second and last row are from before estimating got faster, with one set of seeds.) After that,
each update was limited to trying the best 8 once, instead of repeating that until nothing helps.
Moving keys first often makes something else better. With the bold settings that's 21.637e9 per tenth
with 25 layouts per second.

21.637e9 is the best score that any of the runs found, so it's probably the best there is. From here on
it says more how often that is found, or for swaps 23.172e9, in two runs of 45 s together:

| Search | 400 rounds | 1000 rounds | 2000 rounds |
|---|---|---|---|
| rules | 58 | 88 | |
| rules and swaps | 3 | 10 | 14 |

The default is 1000 rounds. More are a bit better for swaps, but then a single layout takes over 8 s of
CPU time (this was before [generation-speed.md](generation-speed.md)). Trying 4 changes instead of 8 or updating rules every 1 or 2 swaps doesn't make a clear
difference. Because every layout takes longer, `generate` makes 250 of them by default with `-r` or `-s`,
which takes about 10 seconds for rules and 20 with swaps.

The last climb still calculates the effect of every rule, so the result can't be improved by any
single one.

Tried and removed: only updating the rules of layouts that get within 0-3% of the best score with
the old rules. Up to 2.9 times as many layouts per second, but with worse scores.

## Optimization

The reference is `~/Repos/oxeylyzer-magic-reference` (commit 072fd98, never edited).
`oxeylyzer-bench/verify-magic.sh` compares layouts, scores and rules with it for the same seeds:

    cargo build --release -p oxeylyzer-bench
    oxeylyzer-bench/verify-magic.sh ~/Repos/oxeylyzer-magic-reference <data> <normal layout> 64

`<data>` is a shai.json with the new tables. Measure with `target/release/magic`.

| Version | normal, ILS | fixed rules, ILS | rule search |
|---|---|---|---|
| `main` (`oxeylyzer-bench`, 3 runs) | 85.0 | - | - |
| reference (`oxeylyzer-bench`, 3 runs) | 84.1 | - | - |
| reference (`magic`, 3 runs) | 97.1 | 62.1 | 4.36 |
| score all swaps at once | 6413 | 4188 | |
| look up rule gains | 6880 | 4111 | 34.5 |
| skip rule updates and trigrams that can't matter | | | 72.9 |
| keep what gains need closer together | | | 80.8 |

The other algorithms use the same way to score swaps. With the settings of `oxeylyzer-bench`, for the
same seeds and with the same results:

| Algorithm | Layouts | sturdy | opal, fixed rules |
|---|---|---|---|
| SA | 256 | 1.10 -> 0.22 s | 1.83 -> 0.46 s |
| LAHC | 128 | 1.12 -> 0.29 s | 1.92 -> 0.73 s |
| Depth-2 | 32 | 10.19 -> 0.17 s | 20.13 -> 0.39 s |
| VND | 32 | 2.56 -> 0.04 s | 5.88 -> 0.10 s |

The rule searches give the same layouts as the reference for the same seeds, so they use its settings: 25
rounds, updates at each local optimum and all rules. The `magic` tool uses those unless told
otherwise, unlike the REPL.

All 813 normal layouts in `data-files` that load have exactly the same scores and stats as on `main`.

It got a lot faster after this, see [generation-speed.md](generation-speed.md) for how and what limits it now.

### Tried without a gain

- Continuing from a slightly worse layout (up to 1% at first, going down to 0), instead of always going
  back to the best one. It depends on the search, with 1000 rounds and 45 s:

  | Search | Best per tenth | Best score found |
  |---|---|---|
  | rules (2 runs) | same | 88 -> 88 times |
  | rules and swaps (2 runs) | 23.04 -> 23.13e9 | 10 -> at least 17 times |
  | swaps | 20.62 -> 20.59e9 | 8 -> 2 times |
  | rules and swaps, neon | 21.44 -> 21.43e9 | 2 -> 0 times |

  The average layout always gets better (rules 21.09 -> 21.31e9), so it would help when generating only a few
  layouts.
- Updating rules again when they were changed but the keys end up in the same place as before: 10% fewer
  layouts, and the best score is found 85 instead of 92 times with rules, and 4 instead of 11 with swaps too.
- Only using trigrams that are at least 1 in 15,000 for estimates, instead of 1 in 50,000: 7% more
  layouts per second, but not better ones in the same time.
- Removing one or two random rules or swaps each time that keys are moved randomly: 5-10% fewer
  layouts, no difference in the best ones.
- Replacing the first adaptive swap for which something better is found, instead of comparing all of
  them first: 4% more layouts, no difference in the best ones.
- Building for the exact CPU (`target-cpu=native`): 4% slower for normal layouts, 5% faster with rules
  and swaps.
- Estimating the 64 best changes, also uncommon ones, before the last climb tries everything: 1-3%
  more layouts per second for swaps, nothing for rules.
- Adding up the estimates row by row instead of 8 columns at a time: 30% slower than not keeping any
  counts for them at all.
