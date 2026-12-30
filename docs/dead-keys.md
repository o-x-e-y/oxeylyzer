# Dead keys

Notes on dead keys, in addition to [magic-keys.md](magic-keys.md). The corpus has `è` as it is, and the
layout says how to type it:

```json
"layers": { "main": ["... &acc ..."] },
"dead": {
    "acc": { "e": "è", "a": "à", "n": "&acute" },
    "acute": { "e": "é" }
}
```

`&acc` and then `e` types `è`, and `&acc n e` types `é`. `&acute` doesn't have to be on the layout. See
the README of [libdof](https://github.com/o-x-e-y/libdof) for the format.

## Behaviour

- A character is typed with a magic rule if there is one for it, then with its own key on the main layer,
  and then with the shortest dead key sequence. Two sequences that are equally short give an error when
  loading the layout.
- Sequences have at most three keys. Longer ones and rules that output a word stay in the `.dof`, but are
  never used.
- Only dead keys on the main layer are used, or ones that those lead to. A dead key that is only on the
  shift layer, like `"` on US International, is ignored.
- Capitals are the dead key, then shift, then the letter: `È` is `&acc`, shift, `e`. That's how most
  keyboards do it. The corpus has `"` as shift and `'`, so if `'` is typed with a dead key, `"` is counted in
  this way too. A rule for `"` itself is never used.
- Magic rules and adaptive swaps don't change the keys inside a sequence. The character after it sees `è`
  as the previous one, so a rule for `è` works.
- In the REPL dead keys show up as ▲ (then △ ▼ ▽ ■ □ ▶ ▷). `*` also works in pins, and in swaps if there is
  no magic key.
- `analyze` and `compare` show how often each rule is used. They also show what a layout can't type, for
  all layouts. Those characters don't cost anything in the score, so a layout without `è` can look better
  than one with a dead key for it.
- `generate` keeps the rules. Dead keys together with `-r`, `-s` or a letter that is on the layout twice
  aren't supported yet and give an error.
- The desktop app does all of this in the same way. Layouts that can't be analyzed because the language
  data is too old are left out of the list, with the reason above it.
- Layouts with `*` and corpus rules with `*` work the same as before.

## Analysis

The counts of the corpus are rewritten into counts of key presses, like with magic keys. The difference is
that one character can be up to three presses, so everything around it moves further apart.

The corpus has shift before `è`, but the dead key comes before shift. The shift is counted as the first key
of the sequence, and `è` as the rest with shift before the last key. So a shift is always one press, but
which one depends on the next character.

Tests type monkeyracer key by key with `e` and `t` on dead keys, and compare every table with n-grams
counted on the result:

- Characters and bigrams are always equal.
- Trigrams and skipgrams with one key in between are equal, unless the layout has magic rules or swaps.
  Then the character before `aÈ` isn't in the data, which can decide how `a` is typed. Fewer than 1 in
  1,000 are different.
- The two longer skipgrams depend on how many presses the characters in between take. The tables for the
  shorter distances overlap with those characters, so that can be estimated without new data. About 0.1%
  and 1.7% are different in this test.

With realistic rules it matters a lot less. This is the difference in score compared to typing the text key
by key, for 50-60 million characters and three layouts for each language:

| Text | Extra presses | Difference in score |
|---|---|---|
| Bokmål, `å ø æ` with two keys | 2.0% | at most 0.0020% |
| Bokmål, `å ø æ` with three keys | 4.0% | at most 0.0030% |
| Italian, `à è é ì ò ù` | 0.56% | at most 0.0012% |
| Dutch, `é ë ï è ö ü` | 0.09% | at most 0.0002% |

An extra table for the data files would only be worth it above 0.01%. Rewriting the counts takes about 15 ms.

## The score of an extra press

Percentages and scores are per typed character and not per key press, so layouts with and without dead
keys can be compared. But an extra press also adds a trigram, and most of those are good for the score.
Pressing more keys would be a reward.

So every extra press costs as much as the best trigram earns, which is an inroll with the current weights.
The trigrams of a dead key can still be better than those of a key of its own in a bad place, but not
better than the best possible ones. For Italian this is about 0.016 of the score in `analyze`. It's the same
for every layout with the same rules, so it doesn't change what `generate` finds.

## The `italian` data

This is the first language that has its accents back. `*` was 0.59% of all characters, and is now `à è ì ò ù`.
`é` wasn't in the old rules, so it was counted as an unknown character. It's 0.037%,
about half as common as `z` in English.

The nine Italian layouts with `*` have `&acc` now. The vowels give the same accents on all of them. `é` is on
the consonant that gives each layout the best score, because `e` already types `è`. `generate` keeps the key
of the base layout, which isn't always the best one for the new layout. Scores are 0.017 to 0.022 lower than
before, mostly because of the cost above, and their order is the same.

Existing installs keep their old data and layouts, because both have to change together. Other languages
with `*` need their original text to be converted.
