# The best layout with one magic key

How close Opal is to the best layout that the generator finds with a single magic key on 3x10 keys:
the letters, `'` `,` `.` and the magic key in the place of `;`. See [magic-keys.md](magic-keys.md) for how
the generator works.

## Weights

Before [off_home and bottom_row](finger-travel.md) were added. `config.toml` has these weights now, "the
weights in `config.toml`" are the ones from before that.

With the weights in `config.toml`, Sturdy's score is 2.4% below the best one that the generator finds
for its keys, on a scale from the average random layout to that best one. I looked for weights that
make that difference as small as possible, and rounded them. With these it's 1.0%, and generated
layouts look like `bldwz jfou, / nrtsg ymaei / pqkcv xh';.`:

```toml
trigram_precision = 5000

[weights]
sfbs = -10.0
sfs = -1.4
stretches = -0.6
onehands = 0.8
alternates = 0.4
alternates_sfs = 0.1
redirects = -3.0
redirects_sfs = -3.0
bad_redirects = -4.8
bad_redirects_sfs = -6.0
# the rest stays the same
```

So same-finger bigrams and stretches are worse, redirects a bit less bad, and rolls as good as they
were. All of this is with every trigram counted.

## Result

All on the same 3x10 grid with traditional fingering, scores as in `analyze`:

| Layout | Rules that aren't repeats | These weights | `config.toml` weights |
|---|---|---|---|
| QWERTY | - | -0.705 | -0.433 |
| Sturdy | - | 0.418 | 0.468 |
| Opal | its own 9 | 0.303 | 0.388 |
| Opal, best rules for its key positions | 9 | 0.402 | 0.466 |
| Opal, own fingering and adaptive swaps | its own 9 | 0.396 | 0.458 |
| **Best found** | **9** | **0.557** | **0.603** |
| Best found | no limit, uses 24 | 0.569 | 0.609 |

From QWERTY to the best with 9 rules, Opal gets to 80%. With the best rules for the same key
positions it's at 88%, and with its own swaps and fingering at 87%.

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
| Stretches | -18.0% | -23.8% | -26.1% |
| Lsbs | 1.07% | 1.88% | 2.25% |

This is most likely the real maximum: 57 of 795 searches ended with this score and none did better. It
also doesn't depend much on the weights, since the search ends at the same layout (mirrored) with those
in `config.toml`.

Opal wasn't made for these weights, so this doesn't mean it's a worse layout. The score also doesn't
know how hard a rule is to learn.

To generate these, put the weights in `config.toml` and use `generate <layout> 700 -r -m 9`, with a
layout that has these 30 keys.
