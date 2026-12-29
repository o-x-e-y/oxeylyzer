# The best layout with one magic key

How close Opal is to the best layout that the generator finds with a single magic key on 3x10 keys:
the letters, `'` `,` `.` and the magic key in the place of `;`. See [magic-keys.md](magic-keys.md) for how
the generator works.

## Weights

With all trigrams counted, the weights in `config.toml` already give layouts like Sturdy: its score is
within 1% of the best one, relative to the difference between that and random layouts, and generated layouts look
like `bldwz jfou, / nrtsg ymaei / pxkcv qh';.`. That normal layouts usually don't look like that is because
`trigram_precision` takes the first 1000 trigrams in random order, not the most common ones.

To get these I looked for weights with which nothing scores better than Sturdy, and then rounded
those. Rolls stay as good as they were, and stretches are twice as bad. In `config.toml`:

```toml
trigram_precision = 5000

[weights]
stretches = -0.6
onehands = 0.7
alternates = 0.3
alternates_sfs = 0.05
redirects = -3.7
redirects_sfs = -3.0
bad_redirects = -5.2
bad_redirects_sfs = -5.5
# the rest stays the same
```

## Result

All on the same 3x10 grid with traditional fingering, scores as in `analyze`:

| Layout | Rules that aren't repeats | These weights | `config.toml` weights |
|---|---|---|---|
| QWERTY | - | -0.455 | -0.433 |
| Sturdy | - | 0.446 | 0.468 |
| Opal | its own 9 | 0.369 | 0.388 |
| Opal, best rules for these weights | 9 | 0.442 | 0.466 |
| Opal, own fingering and adaptive swaps | its own 9 | 0.441 | 0.458 |
| **Best found** | **9** | **0.578** | **0.603** |
| Best found | 23 | 0.590 | 0.609 |

On a scale from QWERTY to the best with 9 rules, Opal is at 80%. With the best rules for the same key
positions, or with its own swaps and fingering, it's at 87%.

    q d n g w  j f u o y
    r t s ★ b  . m i a e
    l k x c p  v h , ' z

    v -> e   m -> e   n -> s   a -> v   e -> y   y -> e   u -> i   r -> l   z -> e
    repeats: l s o t f d i . k ' q

| | Best found | Opal | Sturdy |
|---|---|---|---|
| Sfb | 0.38% | 1.98% | 0.87% |
| Dsfb | 5.13% | 5.48% | 5.51% |
| Rolls | 49.9% | 48.0% | 44.6% |
| Alternates | 34.1% | 30.8% | 33.4% |
| Redirects | 3.5% | 6.4% | 4.9% |
| Stretches | -18.1% | -23.9% | -26.2% |
| Lsbs | 1.07% | 1.88% | 2.25% |

32 of 411 searches ended at exactly this layout or its mirror image and none were better, so it's most likely
the real maximum for these weights. With `config.toml` weights, 26 of 417 searches end at a similar
layout: `youfj wgndq / eaim. b★str / z',hv pcxkl`.

These numbers are only about what the weights measure. Opal wasn't made for them, and they don't know
that a rule is easy to learn or that the letter of a rule is awkward to give up.
Without a limit on rules the search uses 23, for only 2% more.

To generate these: `generate opal 700 -r -m 9`, with a layout that has the same 30 keys as Opal in libdof.
