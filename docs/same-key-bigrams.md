# Same-key bigrams

`skbs` is the penalty for pressing the same key twice in a row. Before this, a repeat was free: finger
speed is about pairs of different keys, and the distance of a repeat is 0 anyway.

A repeat counts as an sfb with a distance of 1 key, with the same finger strengths. So with `skbs` equal to
`sfbs`, `ll` is as bad as an sfb with the key above it on the same finger. With the default finger weights
that's 1.15 times as bad on middle as on index, 1.5 times on ring and 3.9 times on pinky.

- **Skipgrams count too** (`e_e`), with the same `sfs / sfbs` ratio as for finger speed.
- **The `Skb` stat is only bigrams**, like `Sfb`. It's in key presses, so it goes down when magic types a
  repeat.
- It isn't part of `Sfb` or `Finger Speed`.
- Configs without `skbs` have a weight of 0, and give exactly the same results as before.

## What it does

In shai, 2.7% of bigrams are repeats, which is about 3 times the sfbs of a good layout. So with -10.0 this
weighs a lot, and scores are much lower than before.

- **Normal layouts** can't avoid repeats, only move them to stronger fingers.
- **Magic rules** can avoid them. Without the penalty the best rules for Opal's keys had `en`, now they have
  `ee` and `oo`. Rules can avoid same-key skipgrams as well: `re` types the second `e` of `ere` with magic.

## How it works

It's a cost for each key that only depends on its finger, so the swap table adds it to the costs it has for
each key at each position. Rules and adaptive swaps change how often a key is repeated. The gain of those is
exact, and the estimate treats a key as its own neighbour at a distance of 1.

Normal generation isn't slower. Searching rules is about 5% slower and rules with swaps 9%. With `skbs = 0`
that's 1-2%, so most of it is from the search trying other things.

`verify-magic.sh` and `verify-rules.sh` compare with `skbs` at 0. The normal layouts of `verify-magic.sh` are
different from the old reference since the rounding fix of #43, so compare those with a newer checkout.
