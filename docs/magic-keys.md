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

- **`trigram_precision` is broken for normal layouts on `main`**, and still is here. `AnalyzerData::new`
  takes the first 1000 trigrams in hash map order instead of the most frequent ones. Those are 3.4%
  of all trigrams by frequency, the real top 1000 is 75.7%. Magic layouts do use the most frequent
  ones. Sorting `gen_trigrams` fixes it, but changes what normal generation optimizes for.
- **`rank` and `generate` show a different number than before.** They left out stretches, so they never
  matched `analyze`. All three now show the score from `analyze`.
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
- `data-files` still has the old `shai.json`, so a new install can't analyze magic layouts until it is
  replaced or `load shai` is used.
- PR #43 (rounding) isn't included. Magic tables are always exact, normal ones can be one too low.

## Rule search

Iterated local search like the normal generator: climb with swaps, update the rules, repeat until no
swap and no single rule change helps, then perturb and climb again. When all rules are in use it also
tries replacing one rule by one for another character. It skips replacements for which the separate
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
| **400** | **at each local optimum** | **used >= 0.03%** | **21.39e9** | **16** |
| 400 | at each local optimum | used >= 0.1% | 21.32e9 | 22 |
| 1000 | at each local optimum | used >= 0.1% | 21.28e9 | 9.5 |

(The first row is two sets of seeds.) The bold one is the default. Updating every 3 swaps is as good
within the noise, but finishes few layouts. Until the last climb the search only tries rules that are
used for at least 0.03% of all characters; that last climb tries every rule, so the result still
can't be improved by any single one.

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

### Left to do

- Evaluating rules is still nearly all of the time of a rule search. For one leading character most
  of the work is the same for each output, so they could be evaluated together.
