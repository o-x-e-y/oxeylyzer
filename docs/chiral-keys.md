# Chiral keys

Notes on chiral keys, in addition to [magic-keys.md](magic-keys.md) and
[adaptive-swaps.md](adaptive-swaps.md).

## Behaviour

- A character that is on the main layer exactly twice, once per hand, is chiral. There is no setting
  for it in the `.dof`. After a character on the left hand its right key is used, and the other way
  around.
- That is about the previous character's own key, also when a magic key or swap typed it. Thumbs
  belong to the hand they are on.
- After space, shift, the start of the text, a character that isn't on the layout, another chiral
  letter or the letter itself there is no such hand. All of those use the same key: the one that gives
  the layout the best score with `trigram_precision`, or the left one if both are equally good.
- If a magic rule can type the letter, the magic key is used.
- `analyze`, `compare` and `swap` show how often both keys are used, and which one is used when there is
  no previous hand.

`neon.dof` is the example. Its `y` on the left is used for 1.30% of all characters and the one on the
right for 0.54%.

## Analysis

The key for the letter depends on the letter, the character before it and which hand that one is on.
For one layout that is fixed, so it's part of the same table as magic rules and swaps and exact.
Tests type monkeyracer key by key, looking up every previous character on the layout, and compare all
tables. The right key has a character for private use inside the analyzer.

## Decisions to check

- Space, shift and repeat keys are never chiral, even with one on each hand.
- A layout can have at most 4 chiral letters. More are like any other repeated key.
- With language data from before magic keys, layouts with a letter on both hands work like before.
  With new data these layouts in `data-files` have a different score in `analyze`:

| Layout | Letters | Before | After |
|---|---|---|---|
| scrt (1k, english and du-en_20-80) | `j` `'` | 0.429 | 0.443 |
| proto4 (du-en_20-80) | `;` `q` | 0.374 | 0.394 |
| srnt1 (du-en_20-80) | `q` | 0.375 | 0.393 |
| xpert (shai) | `e` | -0.541 | -0.277 |

  `_test` in oxey_code2 and `t`, `t2`, `t3` and `t4` in oxey_symbols are chiral too, but have hardly
  any characters that are in shai.
