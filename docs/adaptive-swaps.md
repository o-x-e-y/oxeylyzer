# Adaptive swaps

Notes on adaptive swaps, in addition to [magic-keys.md](magic-keys.md). The same machine, corpus and
settings are used for speeds.

## Behaviour

- With `"u": ["e o"]`, the `e` key types `o` and the `o` key types `e` right after a `u`. Longer swaps
  rotate: with `"a b c"` the `a` key types `b`.
- If a magic rule and a swap could both type a character, the magic rule is used.
- Swaps are about letters, so they keep working when keys are moved.
- Only one leading character is supported, others give an error when loading.
- In the REPL, `analyze`, `compare` and `swap` show the swaps and how often they are used. `generate`
  keeps the swaps of the layout, unless it's told to search for them with `-s`. That can be combined
  with `-r` for magic rules, and uses at most `--max-swaps` swaps of two keys (default 4).

`opal_adaptive.dof` is Opal with its real swaps and fingering, from libdof. `opal.dof` doesn't have
them, because the reference for magic keys doesn't know about swaps.

## Analysis

The key for a character still only depends on that character and the one before it. Swaps are extra
entries in the same table as magic rules, and nothing after that knows about them. It is exact: every
table is compared with monkeyracer typed key by key, where libdof decides what each key would do.

## Decisions to check

- Opal's `'` swap is also applied after `"`, since that is shift and `'` in the cleaned corpus. In shai
  that is 22,119 times, compared to 55,246 times after an actual `'`. For `f` it's most of them:
  12,466 times after `"` and 941 after `'`. Together it's 0.005% of all characters.
- A swap can have the leading character itself. After `e`, swapping `e` and `p` types `ee` with two keys.
  The search does find swaps like that.
- Swaps that aren't in use because of magic rules still count towards the limit.

## Searching for swaps

A change to a rule or swap is turned into pairs of characters that move to another key. Everything
that calculates the effect of a change works with those, so rules and swaps can be combined in any
way. The end result can't be improved by any key swap, magic rule or adding, removing or replacing an
adaptive swap. For replacing, each swap is taken out in turn and every other one is tried.

Until the end only swaps that would be used for at least 0.1% of all characters are considered, and
only the 8 rules and swaps with the best estimates are really tried. See
[magic-keys.md](magic-keys.md#how-often-to-update-the-rules). Compared with trying everything, for
45 s and two sets of seeds:

| Search | Rounds | Updated | Tried | Best per tenth | Layouts/s |
|---|---|---|---|---|---|
| swaps | 25 | at each local optimum | all | 19.99e9 | 3.1 |
| **swaps** | **400** | **every 3 swaps** | **best 8** | **20.54e9** | **8.4** |
| swaps and rules | 25 | at each local optimum | all | 21.60e9 | 3.4 |
| **swaps and rules** | **400** | **every 3 swaps** | **best 8** | **22.89e9** | **7.0** |
| swaps and rules | 1000 | every 3 swaps | best 8 | 22.98e9 | 3.6 |
| swaps and rules | 1000 | at each local optimum | best 8 | 22.62e9 | 11 |

Later, with only one round of the best 8 for each update, the last bold one got to 22.98e9 with 12.8
layouts per second.

After that change 1000 rounds became the default, which finds the best score three times as often in the
same time as 400.

The largest single part that's left is the end of the search, about a quarter of the time: 12,600 possible
swaps, each in the place of the 4 current ones, usually two or three times.
