# Mixing languages

`language italian:70 english:30` in the REPL uses 70% Italian and 30% English. The numbers are shares of
the typed characters, so they don't have to add up to 100 and the size of each corpus doesn't matter.
The mix is made from the finished language data, so every language keeps its own corpus rules and the
texts aren't needed. Switching languages in the middle of a sentence isn't counted.

- Every language in a mix needs a number above 0 and at most a million, and can only be in there once.
- Layouts are saved in the folder of the first language, since `:` isn't allowed in file names on Windows.
- `--save <name>` writes the mix as normal language data and switches to it. `corpus` in `config.toml` can
  point to that file. It replaces a language that already has that name, but not one that's in the mix.
- If a language has no tables for magic, adaptive and chiral keys, neither does the mix. Everything else
  works, and the error for layouts with those keys says which language it is.

## How counts are scaled

Every count of a language is multiplied by the same factor, so that its characters are the right share of
1 billion. Averaging the percentages of each table would be slightly off, since languages don't have the
same number of bigrams per character.

The tables can't be rounded separately: `ContextCounts` subtracts them from each other, so a bigram that
ends up lower than the trigrams it's in gives negative counts. Only parts that don't overlap are scaled:

- n-grams of distance 2 with the characters before them
- bigrams without a known character before them
- characters without a known character before them

All characters, bigrams, skipgrams and trigrams are sums of those. The tables for distance 3 and 4 give the
two longer skipgrams. The running total is rounded instead of each count, so rare n-grams don't all
disappear or all become 1. A character that would disappear itself gets a count of 1.

## Large corpora

No analysis uses more than 2 billion characters. Above that everything is scaled down in the same way,
once, when the analyzer is made. Files and mixes always use the original counts, so nothing is rounded
twice, and below the limit nothing changes. The rule search stores counts as `i32`, and refused Bokmål
(2.28 billion) before this. It takes 0.5 s longer to load now.

## The `english` data

`english` is `language shai:1 reddit:1 monkeyracer:1 --save english`. It was a copy of shai before. Reddit
is 47 million characters of comments, used as they are.

Monkeyracer only has 1.9 million characters, so each of those counts 235 times as much as one from shai.
That doesn't give odd results. This is how similar the ranking of 155 layouts is (Spearman), and the
score of the best generated layout for each corpus when it's used for the others:

| | shai | reddit | monkeyracer | english |
|---|---|---|---|---|
| Ranking compared to `english` | 0.978 | 0.993 | 0.988 | |
| Best layout for shai | -0.053 | -0.094 | -0.101 | -0.083 |
| Best layout for reddit | -0.068 | -0.080 | -0.084 | -0.077 |
| Best layout for monkeyracer | -0.080 | -0.094 | -0.071 | -0.082 |
| Best layout for `english` | -0.054 | -0.079 | -0.085 | -0.073 |

(The best ones were found with `config.toml`, and scored with the slightly different default weights.)

Existing installs only get the new `english` if theirs is one of the two that were in the data files
before. Those are recognized by their number of characters.

## Releasing new data

`DATA_COMMIT` in `download.rs` is the commit with the data that a version uses, so new data doesn't change
what older versions download. Installs update when it changes. Push that commit to a branch of its own before
the release: until it's online new installs don't work, and existing ones keep their data and try again at
the next start. Don't push it to `data-files`. Versions 0.3.0 to 0.3.2 always download the newest commit
there, and can't use layouts with dead keys.
