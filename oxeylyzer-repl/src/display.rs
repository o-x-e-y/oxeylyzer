use crate::repl::{ReplResponse, Result};

use std::fmt::Write;
use std::sync::Arc;

use itertools::{EitherOrBoth, Itertools};
use libdof::prelude::Hand;
use oxeylyzer_core::adaptive::swapped_keys;
use oxeylyzer_core::chiral::{right_key, typed_char};
use oxeylyzer_core::fast_layout::*;
use oxeylyzer_core::generate::LayoutStats;
use oxeylyzer_core::generate::engine::Engine;
use oxeylyzer_core::magic::MAGIC_CHARS;
use oxeylyzer_core::rayon::iter::ParallelIterator;
use oxeylyzer_core::{analyzer_data::AnalyzerData, generate::Oxeylyzer};

use ansi_rgb::{Colorable, rgb};
use indicatif::{ParallelProgressIterator, ProgressBar, ProgressStyle};

/// The most characters to show that a layout can't type.
const MAX_UNTYPABLE: usize = 8;

/// Shows `shown`, colored by how often `key` is pressed.
fn heatmap_heat(key: char, shown: char, data: &AnalyzerData) -> String {
    let complement = 215.0 - (data.get_char(key) as f64 / data.char_total as f64) * 1720.0;
    let complement = complement.max(0.0) as u8;
    let heat = rgb(215, complement, complement);

    format!("{}", shown.to_string().fg(heat))
}

pub fn heatmap_string(layout: &FastLayout, data: &AnalyzerData) -> String {
    layout.formatted_with(|key| heatmap_heat(key, typed_char(key, &layout.chiral), data))
}

/// Shows the rules of each magic and dead key and the adaptive swaps with how much they are used, and
/// what the layout can't type.
pub fn rules_string(analyzer: &Oxeylyzer, layout: &FastLayout) -> Result<String> {
    let mut buf = magic_string(analyzer)? + &dead_string(analyzer)?;

    if !analyzer.adaptive().is_empty() {
        writeln!(&mut buf, "Adaptive swaps:")?;
    }
    for (after, swaps) in analyzer.adaptive().iter() {
        let swaps = swaps
            .iter()
            .map(|swap| {
                let usage = swapped_keys(swap)
                    .filter(|(_, to)| {
                        // Magic rules go before swaps
                        !analyzer
                            .magic()
                            .iter()
                            .any(|key| key.rules.get(after) == Some(to))
                    })
                    .map(|(_, to)| analyzer.usage_after(*after, to))
                    .sum::<oxeylyzer_core::Result<f64>>()?;
                let keys = match swap.as_slice() {
                    [a, b] => format!("{a} <-> {b}"),
                    swap => swap.iter().chain(swap.first()).join(" -> "),
                };

                Ok(format!("{keys} {:.3}%", usage * 100.0))
            })
            .collect::<Result<Vec<_>>>()?;
        writeln!(&mut buf, "  after {after}: {}", swaps.join("   "))?;
    }

    let defaults = analyzer.chiral_defaults();
    for (i, (&letter, default)) in layout.chiral.iter().zip(defaults).enumerate() {
        let usage = |key| analyzer.data.get_char(key) as f64 / analyzer.data.char_total as f64;
        writeln!(
            &mut buf,
            "Chiral key {letter}: left {:.3}%, right {:.3}%, {} without a previous hand",
            usage(letter) * 100.0,
            usage(right_key(i)) * 100.0,
            match default {
                Hand::Left => "left",
                Hand::Right => "right",
            }
        )?;
    }

    let untypable = analyzer.untypable(layout);
    if !untypable.is_empty() {
        let total = untypable.iter().map(|(_, usage)| usage).sum::<f64>();
        let shown = untypable.iter().take(MAX_UNTYPABLE);
        let shown = shown.map(|(c, usage)| format!("{c} {:.3}%", usage * 100.0));
        let more = match untypable.len().saturating_sub(MAX_UNTYPABLE) {
            0 => String::new(),
            more => format!("   and {more} more"),
        };
        writeln!(
            &mut buf,
            "Can't be typed: {:.3}% of all characters\n  {}{more}",
            total * 100.0,
            shown.collect::<Vec<_>>().join("   ")
        )?;
    }

    Ok(buf)
}

/// Shows what is typed with each dead key and how much, most used first.
fn dead_string(analyzer: &Oxeylyzer) -> Result<String> {
    let mut buf = String::new();
    let dead = analyzer.dead();

    for (i, (label, &dead_char)) in dead.labels.iter().zip(dead.chars()).enumerate() {
        let sequences = dead.sequences.iter();
        let rules = sequences
            .filter(|(_, keys)| keys[0] == dead_char)
            .map(|(&output, keys)| {
                let usage = analyzer.typed_with_dead_key(output)? * 100.0;
                Ok((keys[1..].iter().join(" "), output, usage))
            })
            .collect::<Result<Vec<_>>>()?;

        writeln!(
            &mut buf,
            "Dead key {dead_char} ({label}): {:.3}% of all characters",
            analyzer.dead_usage(i) * 100.0
        )?;
        let rules = rules.into_iter().sorted_by(|a, b| b.2.total_cmp(&a.2));
        for row in &rules.chunks(5) {
            let row = row.map(|(keys, output, usage)| format!("{keys} -> {output} {usage:.3}%"));
            writeln!(&mut buf, "  {}", row.collect::<Vec<_>>().join("   "))?;
        }
    }

    Ok(buf)
}

/// Shows the rules of each magic key and how much they are used, most used first.
fn magic_string(analyzer: &Oxeylyzer) -> Result<String> {
    let mut buf = String::new();

    for (i, (key, magic_char)) in analyzer.magic().iter().zip(MAGIC_CHARS).enumerate() {
        let (repeats, rules) = key
            .rules
            .iter()
            .map(|(&from, &to)| Ok((from, to, analyzer.usage_after(from, to)? * 100.0)))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .sorted_by(|(.., a), (.., b)| b.total_cmp(a))
            .partition::<Vec<_>, _>(|(from, to, _)| from == to);

        writeln!(
            &mut buf,
            "Magic key {magic_char} ({}): {:.3}% of all key presses",
            key.label,
            analyzer.magic_usage(i) * 100.0
        )?;

        for row in rules.chunks(5) {
            let row = row
                .iter()
                .map(|(from, to, usage)| format!("{from} -> {to} {usage:.3}%"))
                .join("   ");
            writeln!(&mut buf, "  {row}")?;
        }
        if !repeats.is_empty() {
            writeln!(
                &mut buf,
                "  repeats {:.3}%: {}",
                repeats.iter().map(|(.., usage)| usage).sum::<f64>(),
                repeats.iter().map(|(from, ..)| from).join(" ")
            )?;
        }
    }

    Ok(buf)
}

pub fn analyze_layout(analyzer: &Oxeylyzer, layout: &FastLayout) -> Result<String> {
    let mut buf = String::new();
    let stats = analyzer.get_layout_stats(layout);

    writeln!(&mut buf, "{}\n", heatmap_string(layout, &analyzer.data))?;
    let rules = rules_string(analyzer, layout)?;
    if !rules.is_empty() {
        writeln!(&mut buf, "{rules}")?;
    }
    write!(
        &mut buf,
        "{}",
        get_print_layout_stats(&stats, &analyzer.data)?
    )?;

    Ok(buf)
}

/// Generates layouts and shows the best ones. `prepare` gives the analyzer for the rules of a
/// generated layout, and the layout for that analyzer.
pub fn generate_layouts<E: Engine>(
    engine: &E,
    prepare: impl Fn(&FastLayout) -> Result<(Arc<Oxeylyzer>, FastLayout)> + Sync,
    amount: usize,
    based_on: &FastLayout,
    pins: &[usize],
) -> Result<ReplResponse> {
    if amount == 0 {
        println!("Optimizing 0 variants took: 0 seconds");
        return Ok(ReplResponse::Nothing);
    }

    let mut buf = String::new();

    let start = std::time::Instant::now();

    let pb = ProgressBar::new(amount as u64);
    pb.set_style(ProgressStyle::default_bar()
        .template("[{elapsed_precise}] [{wide_bar:.white/white}] [eta: {eta:>3}] - {per_sec:>11} {pos:>6}/{len}")
        .expect("Couldn't initialize the progress bar template")
        .progress_chars("=>-"));

    let mut layouts = engine
        .generate_n_with_pins_iter(amount, based_on, pins)
        .map(|l| {
            let (analyzer, layout) = prepare(&l)?;
            Ok((analyzer.score_with_precision(&layout, usize::MAX), layout))
        })
        .progress_with(pb)
        .collect::<Result<Vec<_>>>()?;

    println!(
        "Optimizing {} variants took: {} seconds",
        amount,
        start.elapsed().as_secs()
    );

    layouts.sort_by(|(score_a, a), (score_b, b)| {
        score_b.cmp(score_a).then_with(|| a.keys.cmp(&b.keys))
    });
    layouts.dedup_by(|(_, a), (_, b)| {
        a.keys == b.keys && a.magic == b.magic && a.adaptive == b.adaptive
    });

    for (i, (score, layout)) in layouts.iter().enumerate().take(10) {
        let (analyzer, layout) = &prepare(layout)?;
        writeln!(
            &mut buf,
            "#{i}, score: {:.5}\n{}",
            (*score as f64) / (analyzer.data.char_total as f64) / 100.0,
            heatmap_string(layout, &analyzer.data),
        )?;
        if layout.magic != based_on.magic || layout.adaptive != based_on.adaptive {
            writeln!(&mut buf, "{}", rules_string(analyzer, layout)?)?;
        }
    }

    let layouts = layouts
        .into_iter()
        .map(|(_, layout)| layout)
        .collect::<Vec<_>>();

    Ok(ReplResponse::multiple_layouts(&layouts, buf))
}

fn format_per_finger(values: &[f64; 10]) -> String {
    let f = |v| format!("{v:.3}");

    let mut left_hand = Vec::new();
    for v in values.iter().take(5) {
        left_hand.push(f(v))
    }

    let mut right_hand = Vec::new();
    for v in values.iter().rev().take(5) {
        right_hand.push(f(v))
    }

    let legend = "   Pinky   Ring    Middle  Index   Thumb\n";
    let left_hand = format!("L: {}\n", left_hand.join(", "));
    let right_hand = format!("R: {}\n", right_hand.join(", "));

    format!("{legend}{left_hand}{right_hand}")
}

pub fn get_print_layout_stats(stats: &LayoutStats, data: &AnalyzerData) -> Result<String> {
    let fmt_score = |base| (base as f64) / (data.char_total as f64) / 100.0;

    let mut buf = String::new();

    writeln!(
        &mut buf,
        concat!(
            "Sfb:  {:.3}%\nSkb:  {:.3}%\nDsfb: {:.3}%\n\nFinger Speed: {:.3}\n",
            "{}\nStretches: {:.3}%\nScissors: {:.3}%\nLsbs: {:.3}%\n",
            "Pinky Ring Bigrams: {:.3}%\n\n",
            "Off Home: {:.3}%\n{}\nBottom Row: {:.3}%\n{}",
        ),
        stats.sfb,
        stats.skb,
        stats.dsfb,
        stats.fspeed,
        format_per_finger(&stats.finger_speed.map(|v| v * 10.0)),
        stats.stretches,
        stats.scissors,
        stats.lsbs,
        stats.pinky_ring,
        stats.off_home.iter().sum::<f64>(),
        format_per_finger(&stats.off_home),
        stats.bottom_row.iter().sum::<f64>(),
        format_per_finger(&stats.bottom_row),
    )?;

    let t = &stats.trigram_stats;

    writeln!(
        &mut buf,
        "Inrolls: {:.3}%\n\
			Outrolls: {:.3}%\n\
			Total Rolls: {:.3}%\n\
			Onehands: {:.3}%\n\n\
			Alternates: {:.3}%\n\
			Alternates (sfs): {:.3}%\n\
			Total Alternates: {:.3}%\n\n\
			Redirects: {:.3}%\n\
			Redirects Sfs: {:.3}%\n\
			Bad Redirects: {:.3}%\n\
			Bad Redirects Sfs: {:.3}%\n\
			Total Redirects: {:.3}%\n\n\
			Bad Sfbs: {:.3}%\n\
			Sft: {:.3}%\n\
			Score: {:.3}",
        t.inrolls,
        t.outrolls,
        (t.inrolls + t.outrolls),
        t.onehands,
        t.alternates,
        t.alternates_sfs,
        (t.alternates + t.alternates_sfs),
        t.redirects,
        t.redirects_sfs,
        t.bad_redirects,
        t.bad_redirects_sfs,
        (t.redirects + t.redirects_sfs + t.bad_redirects + t.bad_redirects_sfs),
        t.bad_sfbs,
        t.sfts,
        fmt_score(stats.score),
    )?;

    Ok(buf)
}

pub fn get_print_compare_layouts(
    a1: &Oxeylyzer,
    l1: &FastLayout,
    a2: &Oxeylyzer,
    l2: &FastLayout,
) -> Result<String> {
    let mut buf = String::new();

    heatmap_string(l1, &a1.data)
        .split('\n')
        .zip(l1.formatted_string().split('\n'))
        .zip_longest(heatmap_string(l2, &a2.data).split('\n'))
        .map(|z| match z {
            EitherOrBoth::Both((r1, f), r2) => {
                let width = 32usize.saturating_sub(f.chars().count());
                let spaces = std::iter::repeat_n(' ', width).collect::<String>();
                writeln!(&mut buf, "{r1}{spaces}{r2}")
            }
            EitherOrBoth::Left((r1, _)) => writeln!(&mut buf, "{r1}",),
            EitherOrBoth::Right(r2) => writeln!(&mut buf, "{: <32}{r2}", ""),
        })
        .try_for_each(|e| e)?;

    Ok(buf)
}

pub fn get_print_compare_stats(
    s1: &LayoutStats,
    s2: &LayoutStats,
    data: &AnalyzerData,
) -> Result<String> {
    let fmt_score = |base| (base as f64) / (data.char_total as f64) / 100.0;

    let mut buf = String::new();

    let ts1 = &s1.trigram_stats;
    let ts2 = &s2.trigram_stats;

    writeln!(
        &mut buf,
        concat!(
            "\n",
            "Sfb:                {: <11} Sfb:                {:.3}%\n",
            "Skb:                {: <11} Skb:                {:.3}%\n",
            "Dsfb:               {: <11} Dsfb:               {:.3}%\n",
            "Finger Speed:       {: <11} Finger Speed:       {:.3}\n",
            "Stretches:          {: <11} Stretches:          {:.3}\n",
            "Scissors:           {: <11} Scissors:           {:.3}%\n",
            "Lsbs:               {: <11} Lsbs:               {:.3}%\n",
            "Pinky Ring Bigrams: {: <11} Pinky Ring Bigrams: {:.3}%\n",
            "Off Home:           {: <11} Off Home:           {:.2}%\n",
            "Bottom Row:         {: <11} Bottom Row:         {:.2}%\n\n",
            "Inrolls:            {: <11} Inrolls:            {:.2}%\n",
            "Outrolls:           {: <11} Outrolls:           {:.2}%\n",
            "Total Rolls:        {: <11} Total Rolls:        {:.2}%\n",
            "Onehands:           {: <11} Onehands:           {:.3}%\n\n",
            "Alternates:         {: <11} Alternates:         {:.2}%\n",
            "Alternates Sfs:     {: <11} Alternates Sfs:     {:.2}%\n",
            "Total Alternates:   {: <11} Total Alternates:   {:.2}%\n\n",
            "Redirects:          {: <11} Redirects:          {:.3}%\n",
            "Redirects Sfs:      {: <11} Redirects Sfs:      {:.3}%\n",
            "Bad Redirects:      {: <11} Bad Redirects:      {:.3}%\n",
            "Bad Redirects Sfs:  {: <11} Bad Redirects Sfs:  {:.3}%\n",
            "Total Redirects:    {: <11} Total Redirects:    {:.3}%\n\n",
            "Bad Sfbs:           {: <11} Bad Sfbs:           {:.3}%\n",
            "Sft:                {: <11} Sft:                {:.3}%\n\n",
            "Score:              {: <11} Score:              {:.3}\n"
        ),
        format!("{:.3}%", s1.sfb),
        s2.sfb,
        format!("{:.3}%", s1.skb),
        s2.skb,
        format!("{:.3}%", s1.dsfb),
        s2.dsfb,
        format!("{:.3}", s1.fspeed),
        s2.fspeed,
        format!("{:.3}", s1.stretches),
        s2.stretches,
        format!("{:.3}%", s1.scissors),
        s2.scissors,
        format!("{:.3}%", s1.lsbs),
        s2.lsbs,
        format!("{:.3}%", s1.pinky_ring),
        s2.pinky_ring,
        format!("{:.2}%", s1.off_home.iter().sum::<f64>()),
        s2.off_home.iter().sum::<f64>(),
        format!("{:.2}%", s1.bottom_row.iter().sum::<f64>()),
        s2.bottom_row.iter().sum::<f64>(),
        format!("{:.2}%", ts1.inrolls),
        ts2.inrolls,
        format!("{:.2}%", ts1.outrolls),
        ts2.outrolls,
        format!("{:.2}%", (ts1.inrolls + ts1.outrolls)),
        (ts2.inrolls + ts2.outrolls),
        format!("{:.3}%", ts1.onehands),
        ts2.onehands,
        format!("{:.2}%", ts1.alternates),
        ts2.alternates,
        format!("{:.2}%", ts1.alternates_sfs),
        ts2.alternates_sfs,
        format!("{:.2}%", (ts1.alternates + ts1.alternates_sfs)),
        (ts2.alternates + ts2.alternates_sfs),
        format!("{:.3}%", ts1.redirects),
        ts2.redirects,
        format!("{:.3}%", ts1.redirects_sfs),
        ts2.redirects_sfs,
        format!("{:.3}%", ts1.bad_redirects),
        ts2.bad_redirects,
        format!("{:.3}%", ts1.bad_redirects_sfs),
        ts2.bad_redirects_sfs,
        format!(
            "{:.3}%",
            (ts1.redirects + ts1.redirects_sfs + ts1.bad_redirects + ts1.bad_redirects_sfs)
        ),
        (ts2.redirects + ts2.redirects_sfs + ts2.bad_redirects + ts2.bad_redirects_sfs),
        format!("{:.3}%", ts1.bad_sfbs),
        ts2.bad_sfbs,
        format!("{:.3}%", ts1.sfts),
        ts2.sfts,
        format!("{:.3}", fmt_score(s1.score)),
        fmt_score(s2.score),
    )?;

    Ok(buf)
}
