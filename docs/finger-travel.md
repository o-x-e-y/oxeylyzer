# Finger travel

`off_home` and `bottom_row` replace `max_finger_use`. Together with [`skbs`](same-key-bigrams.md) they are the only metrics that look at single keys.
Everything else is about pairs and trigrams, so a finger that keeps moving, or a common letter on the
bottom row, cost nothing as long as the pairs it's in are rare.

- **`off_home`** is how often a finger presses any other key than the one it rests on.
- **`bottom_row`** is how often a finger presses a key that is lower than where it rests.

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

This works for angle mod, nokwts, meteorite and Buggy too. In a collection of 3843 layouts, 3683 rest on the middle row with all fingers. The others are mostly numpads,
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

Both are a cost for each position, so the swap table adds them to the costs that it already has for each
key at each position, and the rule search adds them to its gains and estimates exactly.
Normal generation is about 3% faster than when home was the key that a finger uses the most, and
searching rules and swaps isn't slower.

## Decisions to check

- **Home used to be the key that a finger uses the most.** That didn't need a guess, but it could be on
  the top row for free. With angle mod, the best layout for Starling's columns had `r` on top and `y`
  at home, just because that has slightly better stretches.
- `verify-magic.sh` and `verify-rules.sh` compare with both weights at 0.
