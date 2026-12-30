[![CI](https://github.com/oxey/oxeylyzer/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/oxey/oxeylyzer/actions/workflows/ci.yml)

# Oxeylyzer

Oxeylyzer is a keyboard layout analyzer and generator. It comes in two forms: a command-line REPL and a graphical desktop app built with Tauri.

## Downloads

Installers are available on the [Releases page](https://github.com/o-x-e-y/oxeylyzer/releases). Grab the appropriate one for your platform and run it — no build step required. They all have both the desktop app and the REPL:

```
oxeylyzer          starts the desktop app
oxeylyzer --gui    starts the desktop app
oxeylyzer --repl   starts the REPL
```

- **Linux:** the `.deb` and `.rpm` add `oxeylyzer` to your `PATH`. If you installed the REPL with `cargo install` before, run `cargo uninstall oxeylyzer` first, because it has the same name and would start instead. With the AppImage, use `./oxeylyzer_<version>_amd64.AppImage --repl`.
- **Nix:** `nix run github:o-x-e-y/oxeylyzer` for the desktop app, `nix run github:o-x-e-y/oxeylyzer -- --repl` for the REPL. Only for `x86_64-linux`.
- **Windows:** the REPL opens in its own window. `oxeylyzer` isn't in your `PATH`, so press `Win+R` and run `"%LOCALAPPDATA%\oxeylyzer\oxeylyzer.exe" --repl`. If you used the `.msi`, it's `"%PROGRAMFILES%\oxeylyzer\oxeylyzer.exe" --repl`.
- **macOS:** the program is inside the app. To use it as `oxeylyzer` in a terminal, run this once and open a new terminal:
  ```bash
  echo 'alias oxeylyzer=/Applications/oxeylyzer.app/Contents/MacOS/oxeylyzer' >> ~/.zshrc
  ```

---

## Desktop App (Tauri GUI)

The GUI provides a visual interface for all the core analyzer features:

- **Analyze** — Select any loaded layout to see a full stats breakdown, with how much its magic, dead and chiral keys and adaptive swaps are used. The keyboard is displayed with a color-coded heatmap. You can dig into bigram lists (SFBs, dSFBs, skipgrams, etc.) and click any entry to highlight the involved keys. Individual keys can be disabled on the fly to explore how a layout would score without a given key contributing.
- **Compare** — Pick two layouts side by side and see their stats rendered in a diff-style view so differences jump out immediately.
- **Generate** — Run the generator from the GUI with a configurable iteration count. Keys can be pinned to lock them in place during generation, which dramatically speeds up the search if you already know your vowel block or other anchors. It can also search for magic rules and adaptive swaps. Results can be saved directly.
- **Edit** — Inspect and edit the raw DOF JSON for any layout. You can rename layouts, swap keys interactively, or fork a layout under a new name.
- **Layouts** — Browse all currently loaded layouts at a glance, and include those of other languages.
- **Language** — Switch to another language or to a mix of them, and make data from your own texts with a [corpus config](#making-your-own-language-data).
- **Config** — Edit all analyzer weights in a form UI. Presets can be saved and loaded so you can quickly switch between different scoring profiles without touching config files.

### Building the GUI from source

You'll need the standard Tauri v2 prerequisites — see [tauri.app/start/prerequisites](https://tauri.app/start/prerequisites/) for the full list (Rust, system webview libraries, Node.js).

Once prerequisites are in place:

```bash
cd oxeylyzer-tauri
npm install          # or: bun install
npm run tauri dev    # dev mode with hot reload
npm run tauri build  # production build
```

---

## REPL

### Building with cargo

The [installers](#downloads) already have the REPL. You can also build only the REPL, which doesn't need any of the GUI's libraries. To do that, clone the repo and make sure you have rust nightly installed. If you have, skip the next step.

To install rust, visit [the official installation page](https://www.rust-lang.org/learn/get-started) and follow the instructions there. When installing, make sure you add rust to PATH. Once you have installed, you may need to restart in order for the command to be recognised. After restarting, you can try running `rustup install nightly` and `rustup default nightly` to make sure the compiler can use all unstable features.

Once you have done this, you can open a terminal in the folder you cloned into, and run `cargo run --release`. This will build and run the project. For future uses you can use this command again, or `cargo install --path ./` from within the root folder of the project, which makes it runnable from anywhere as `oxeylyzer`!

### Using the repl

Type `help` to get all commands with their explanation, and `<command> help` to get a more detailed description about it. Should be pretty self-explanatory :thumbsup:

The REPL supports the following main commands:

- **analyze** — Show a full stat breakdown for a layout by name.
- **compare** — Compare two layouts and see how their stats differ.
- **rank** — Rank all loaded layouts by a specific metric.
- **generate** (alias **improve**) — Generate new layouts. `generate semimak 1000` uses the keys, board and fingering of `semimak` as the base; its arrangement is shuffled first, so you get fresh layouts rather than tweaks of it. Without a name (`generate 1000`), the best-ranked loaded layout is the base. Run with `1000` iterations usually, though `500` gives pretty good results too.
- **language** — Switch to another language, or to a mix: `language italian:70 english:30` counts 70% of the typed characters as Italian and 30% as English. The numbers don't have to add up to 100. Add `--save <name>` to keep the mix as a language of its own. See [docs/mix-languages.md](docs/mix-languages.md).
- **load** — Load a language corpus. Use `--raw` to load without any corpus rules applied.
- **config** — Edit analyzer weights from within the REPL.
- **save** / **remove** — Save or remove a layout.

As a piece of advice, if you for example have a vowel block in mind you want to use, pinning it can speed up your generation process by a _lot_. For example, if you know you want `eu ao i` (for English) you can run `generate semimak <amount> -p euaoi` (or use any other layout with this vowel setup) to get about a 250% speed increase or something similar, just by pinning 5 keys.

---

## Configuration

There are a lot of metrics that can be configured, which all happens in the `config.toml`. The keys used in generation come from the base layout, so to generate with a different set of keys, make a layout with those keys and generate from it.

### Pins
Pins lock characters to their position in the base layout while everything else is optimized: `generate <layout> <amount> -p abc` keeps `a`, `b` and `c` where they are in `<layout>`. This is useful if you want certain keys to be in certain locations.

### Defaults
`language` is the language the repl starts out in, and `trigram_precision` is the amount of trigrams that are used during generation, most frequent first. There is also `keyboard_type`, which sets some values for the heatmap the analyzer uses. This has a few settings:

* Ansi - Iso - JIS - Rowstag:

Default fingering, no angle mod. This means lower left is punished quite heavily.

* Iso Angle:

Same as the above, except left bottom now has a lower weight.

* Ansi Angle:

Same as Iso Angle, except it punishes the bottom left pinky a lot to have nothing important go there, and make sure it can easily go to qwerty `b`. Note that this only changes the heatmap, it won't change sfb calculation.

* Ortho:

Punishes certain positions slightly more and others slightly less due to stagger. Homerow weights unchanged. Useful if you have an ortho keyboard.

* Colstag

Punishes some top row positions a bit more than ortho, others a bit less. Useful if you have board with column stagger.

### Weights

This is where the magic happens.

#### Heatmap

A metric that uses a preset heatmap to make sure high freq keys don't go into very faraway locations, even if it works out everywhere else. If you wouldn't use this, you might get similar indexes to whorf where something that's high freq is placed somewhere off to the side with everything else clustered around it to minimize distance.

#### Fspeed

Short for finger speed, and is basically a weighted sum of sfbs, dsfbs, and some weaker versions of those (up to skipgrams with 3 chars inbetween) _accounting for distance and finger strength_. This is extremely useful because it allows you to more accurately assess how bad certain high speed movement is.

#### Skbs

Same-key bigrams, so pressing the same key twice in a row like `ll`. These count as an sfb with a distance of 1 key, also accounting for finger strength. See [docs/same-key-bigrams.md](docs/same-key-bigrams.md).

#### Lateral Penalty

A penalty multiplied directly by lateral distance in fspeed. Did not give the results I hoped for so it's 1.0 by default, which is no extra penalty.

#### Dsfb ratio

A ratio which is used to weigh dsfbs and their variants _compared to sfbs_. Because dsfbs are usually around 6% frequency on normal keyboards and sfbs around 1%, the default is 0.11 which comes down to dsfbs being 66% as important as sfbs.

#### Scissors

Scissors are kind of a loosey goosey pattern that refers in essence to adjacent keys jumping up or down 2 rows, e.g. qwerty `u,`, `ex`, `qx` etc. Qwerty `im`, `in` and `ec` (assuming you use angle mod) are excluded from this, while 2 others are added, being qwerty `qs` and `pl`. It's not super precise, but it's very useful for checking your layout doesn't have a lot of very wonky patterns on it.

#### Inrolls and Outrolls

These are defined as trigrams, being 2 keys on one hand into one in the other, or vice versa. The two keys on the same hand cannot be sfbs. Inrolls mean the flow is inward, e.g. `pinky -> middle`, `ring -> index`, whereas outrolls are the opposite. These are generally considered the fastest pattern on a layout.

#### Onehands

Onehands are trigrams on the same hand that all flow in a particular direction, e.g. `pinky -> ring -> middle` or `ring -> middle -> index`. Inconsistent but you generally don't want to punish those.

#### Alternates and Alternates Sfs

Alternation is a trigram where the first and third keys are on the same hand, but not the middle one, e.g. qwerty `ake` or `pen`. Sfs stands for Same Finger Skipgram, and is a special (worse) case of Alternation where you press the 1st and 3rd key with the same finger, which tends to be quite a lot slower.

#### Redirects and Bad Redirects

Redirects are trigrams where you press all three keys with the same hand, but they change direction. Examples include qwerty `ads`, `pul`, `era`. Bad redirects are a special case of these, where none of the keys include index, which makes them worse. Normal redirects are considered okay-ish in some cases, but generally you want to punish redirects at least a little bit, and bad redirects even more.

#### Off Home

How often a finger presses any other key than the one it rests on, with a weight for each finger. Pressing a key a lot is fine, like `e` on pinky, but moving a lot isn't. It is useful for columns that do well on paper but keep the finger moving, like `pnb` pinky.

#### Bottom Row

How often a finger presses a key that is lower than where it rests, with a weight for each finger. Where a finger rests depends on the keyboard and the fingering, see [docs/finger-travel.md](docs/finger-travel.md).

---

## Making your own language data

You need two things: a text, and a corpus config with the same name that says how to clean it. Both go in the data folder:

| | Data folder |
|---|---|
| Linux | `~/.local/share/oxeylyzer` |
| macOS | `~/Library/Application Support/oxeylyzer` |
| Windows | `%APPDATA%\oxeylyzer\data` |

For example, for Icelandic:

1. Put your text in `static/text/icelandic/`. It can be any number of plain text files (UTF-8), with any name.
2. Make `static/corpus_configs/custom/icelandic.toml`:
   ```toml
   sources = ["../../text/icelandic"]
   inherits = ["../provided/default.toml"]
   letters_to_lowercase = "áðéíóúýþæö"
   ```
3. Run `load icelandic` in the REPL, or load it on the Language screen of the desktop app. This makes `static/language_data/icelandic.json` and switches to it.

After that, `language icelandic` is enough. Layouts are saved separately for each language, use `include` to add those of another one. There already are configs for a lot of languages in `static/corpus_configs/provided/`, and for those you only need the text.

To combine languages, make data for each of them and mix those with `language`, instead of putting the texts in one folder. That way the size of the texts doesn't matter, and each language keeps its own rules.

If you want to use what you type yourself, any log works as long as it's a file with the text you typed, without things like timestamps and key names.

### Corpus config files

These set the exact keys you want to treat differently. When you run `load <language>`, the config file with that name is used. With `--raw`, everything barring control characters will be maintained, which is useful if you're not sure on what rules to create yet.

All folders in `static/corpus_configs` are searched for this, so you can keep your own rulesets in a different folder to keep things nice and tidy. All characters not specified will be simulated but discarded in the final result. Paths are relative to the config file. The allowed fields are the following:

#### sources

An array `[]` of files and folders with text. All of them are added together, so larger ones count for more.

#### inherits

This is an array `[]` that contain references to other config files. Most provided configs use `./default.toml`, which has a couple of useful formatting features like unshifting latin characters and some punctuation and changing some unconventional quotation marks to the more common appostrophe (which itself is the unshifted version of `"`). One caveat is that what those files inherit themselves isn't used, so list everything you need: `dutch_en` inherits both `./default.toml` and `./dutch.toml`.

#### letters_to_lowercase

This takes a string of lowercase characters. What this will do is that in the data, it will retain the lowercase letters provided as normal, and store the uppercase variants (if a proper one exists) as `⇑<char>`. That `⇑` is a shift press, where for example on qwerty `mU` would not actually be a true sfb because there's a shift press inbetween `m` and `u`. This does not work for e.g. symbols, which have their own function.

#### punct_unshifted

This takes two strings: `from`, a string which contains the UPPERCASE version of the punct, and `to`, which is a string of equal length what the uppercase punct will be transformed into (also with a shift press like uppercase letters). You can use this to test different combinations of punct if you want, though the default ones are probably fine for most use cases.

#### one_to_one

This basically does what `punct_unshifted` does, except it doesn't add the shift press. This is useful if you have certain characters you'd rather transform into something else. I use this to normalize some uncommon punctuation, but there are probably other usecases for this.

#### multiple

This takes a `list` attribute which is an array `[]` of arrays. The arrays inside contain two elements: a single character, and the sequence of keys this character should be converted into. For accents it's usually better to keep the letters as they are with `letters_to_lowercase` and put a [dead key](#accents-and-dead-keys) on the layout, because then you can change how they're typed without making the data again. Languages like Spanish and French still use `multiple` to turn accented letters into an accent key (denoted by `*`) + letter. On a layout, that accent key is a `*` on the main layer.

This also takes an optional argument `uppercase_versions`, which takes a `true/false` value. This is false by default, but when set to true it will also generate uppercase versions of these sequences. For example, if you have an `["ç", "*c"]` rule, you will get `["Ç", "*c"]` completely for free which is useful for these alphabetic conversions. This doesn't add a shift press.

### Coming up with good rules

Having made rules for a lot of languages at this point, I've found a decent workflow to create good corpus rules, even if you know very little about a language. This takes a few steps:

#### Accents and dead keys

If a language has accented letters that don't all get their own key, add them to `letters_to_lowercase` like any other letter. The layout then says how to type them, with `dead` in its `.dof` file:

```json
"layers": {
    "main": ["q m p c g  &acc , o u j", "..."]
},
"dead": {
    "acc": { "a": "à", "e": "è", "r": "é" }
}
```

Here `&acc` and then `e` types `è`. The letter doesn't have to look like the accented one, so `r` can type `é`. A dead key can also lead to another one for sequences of three keys, with `"n": "&acute"` in `acc` and `"acute": { "e": "é" }`. If a letter has its own key on the main layer, that one is used. `analyze` shows how much every rule is used and what the layout can't type. See [docs/dead-keys.md](docs/dead-keys.md) for the details.

#### Latin languages

1. Run `load <language> --raw`. This will create a data file in `static/language_data` with all control keys removed. It will however maintain everything else. It has the same name as the normal data, so run `load <language>` again when you're done.

2. Once you have this file, you use it to get an idea on what keys are common, what keys should get a dedicated key on main layer, if you maybe want an accent key and for what keys, that kinda stuff.

(Accent key specific, both for dead keys and for `*` rules:)
3. If you do think you need an accent key, you need to figure out how it should work. Not all accents are equal: some accented characters might actually require their own key, like `é` in French, which occurs about 2.3% - much more common than some other letters of the 'regular' alphabet. For languages like Spanish which only have one instance of accents, using a format of `<accented letter> -> <accent key><letter>` is enough, but for French for example, which has a _lot_ of different accents, I still use a single accent key (denoted further with `*`).

The way I do this is have the most common set of accents act like this (for French this is `^`), but have the rest simulate a keypress inbetween the accent key and the actual letter. For example, `ú` becomes `* u`. This means that, with an accent key on the same hand as the keys that are supposed to be accented, you can pretend the whole sequence is alternated, where the 'space' is a key on homerow on the opposite hand. You go `*`->`<key on opposite hand>`->`<letter>`. This is fine because the rest is extremely low freq, so having three (comfortable!) presses to type them is super convenient.

You could theoretically use two accent keys, but I think this is only useful if there's two types of accents, and nothing else exists. Pretty often even if you have a lot of different accents, using a single one is fine: You can see this in Czech really well, where accents are all over the place, but there's only one or two for each letter, so you can use the same accent key and still make it work.

4. If you know some double keys are very common, you can consider using them as dedicated keys as well. This has to be done as corpus preprocessing with your own script, and cannot be set by these rules. I do have plans to change this however.

5. Once you have this figured out, this is _usually_ enough to create a full ruleset. You use `inherits = ["../provided/default.toml"]`, add the non-default alphabet keys that you think deserve a dedicated key to `letters_to_lowercase`, also add the letters that you type with a dead key, and put the dead key on your layouts.

#### Non-latin languages

The workflow for this is a bit different. You still use step 1 and 2 just fine, but the amount of characters might be wildly different, and you wouldn't want to inherit `default.toml` because keeping latin characters is not what you want. Especially if there are a (lot) more characters in the alphabet, you will have to dive deeper into how typing is usually done within that lanugage if you're not sure, and how to optimize it. It might for example be a good idea to create rules with the language-specific IME/prediction in mind, if possible. Also keep in mind you might need to add script-specific punctuation if such a thing exists.
