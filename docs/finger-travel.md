# Finger travel

`off_home` and `bottom_row` replace `max_finger_use`. They are the only metrics that look at single keys.
Everything else is about pairs and trigrams, so a finger that keeps moving, or a common letter on the
bottom row, cost nothing as long as the pairs it's in are rare.

- **`off_home`** is how often a finger presses any other key than the one it uses the most. It doesn't
  matter where those keys are, so it works for any board.
- **`bottom_row`** is how often a finger presses a key that is lower than where it rests. This also counts
  the most used key.

Both have a weight for each finger, per press. `analyze` shows them for each finger.

`max_finger_use` never checked if a finger was over its maximum, and had one penalty for all fingers. It
added the same to every layout, whatever it was set to. Configs that still have it load fine, and
without the new sections both weights are 0.

## Where a finger rests

A `.dof` doesn't say, and boards like Buggy's don't have rows. So this picks one key per finger, for all
fingers of a hand at once, with the lowest total of:

- stretches between neighbouring fingers, times 10;
- how uneven the keys are, with the same finger lengths as stretches, times 2;
- the distance to the other keys of each finger;
- a bit for being higher up. Fingers with only two keys could rest on either, and this way a home row
  doesn't count as the bottom row.

In a collection of 3843 layouts, 3683 rest on the middle row with all fingers. The others are mostly numpads,
one-handed layouts and boards without three rows.

## Weights

| | Pinky | Ring | Middle | Index |
|---|---|---|---|---|
| `off_home` | -1.0 | -0.4 | -0.3 | -0.2 |
| `bottom_row` | -2.0 | -1.0 | -0.3 | 0.0 |

The other weights are now the ones from [best-magic-layout.md](best-magic-layout.md). These were picked by
looking at what they generate. From a quarter to twice as strong, generated layouts only have rare
letters on the bottom row of the ring and pinky. Of 29 known layouts, Sturdy, Graphite, Maya and Gallium
score the best.

## Speed

Off home only depends on the key that a finger uses the most and the next one, so it can be added to
the scores that the swap table already has for each key on each finger, with a correction for swaps with
a most used key. Bottom row is a cost for each position. With both weights at 0, normal generation is
2% slower than without them (820 and 834 layouts/s). With the weights above it's 855, because climbs are
shorter. Searching rules and swaps is as fast as before.

The rule search adds both to its gains exactly. In its estimates, a key is either off home or not, which
ignores that another key can become the most used one.

## Decisions to check

- **The most used key can be on the top row.** That counts as home, so `e` on the top row of the ring
  finger costs nothing. The best magic layout with adaptive swaps has that, but the second best doesn't
  and scores 0.0002 less.
- `verify-magic.sh` and `verify-rules.sh` compare with both weights at 0.
