//! Measures generation with normal keys, fixed magic rules, or a search for magic rules.
//!
//! With `--count`, prints the layout, rules and score of each seed, so the output of two versions
//! can be compared. With `--time`, runs seeds until the time is up and prints a summary.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::bail;
use oxeylyzer_core::{
    data::Data,
    fast_layout::FastLayout,
    generate::{
        Oxeylyzer,
        annealing::SimulatedAnnealing,
        depth::{DepthTwoHillClimber, VariableNeighborhoodDescent},
        engine::Engine,
        hill_climber::CachedHillClimber,
        ils::IteratedLocalSearch,
        lahc::LateAcceptanceHillClimbing,
        magic_search::MagicSearch,
    },
    layout::Layout,
    weights::Config,
};

xflags::xflags! {
    cmd magic {
        /// `ils`, `hill`, `sa`, `lahc`, `d2` or `vnd` to keep the rules of the layout, `rules` to search for magic rules,
        /// `swaps` to search for adaptive swaps or `both`. `fixed` keeps them too, but uses the
        /// search that supports chiral keys
        required mode: String
        /// Language data file
        required data: PathBuf
        /// Layout to generate from
        required layout: PathBuf
        /// Config file with the weights (default: ./config.toml)
        optional --config config: PathBuf
        /// Print the results of this many seeds
        optional -n, --count count: u64
        /// Run for this many seconds (default: 30)
        optional -t, --time time: u64
        /// The first seed (default: 0)
        optional -s, --seed seed: u64
        /// Amount of threads (default: all)
        optional -j, --threads threads: usize
        /// Positions to pin, separated by commas
        optional --pins pins: String
        /// The most rules to use
        optional --max-rules max_rules: usize
        /// The most adaptive swaps to use
        optional --max-swaps max_swaps: usize
        /// How often a swap has to be used to be tried before the end of the search
        optional --min-swap-usage min_swap_usage: f64
        /// Accepted swaps between rule updates, 0 updates them at each local optimum
        optional --swaps-per-update swaps_per_update: usize
        /// How often a rule has to be used to be tried before the end of the search
        optional --min-rule-usage min_rule_usage: f64
        /// Only try this many of the most promising rules and swaps until the end of the search
        optional --candidates candidates: usize
        /// Random swaps between climbs
        optional --perturb-swaps perturb_swaps: usize
        /// Amount of climbs after the first
        optional --rounds rounds: usize
    }
}

fn main() -> anyhow::Result<()> {
    let flags = Magic::from_env_or_exit();

    let config_path = flags.config.unwrap_or_else(|| "config.toml".into());
    let config = Config::with_loaded_weights(config_path)?;
    let base = Oxeylyzer::new(Data::load(&flags.data)?, config);
    let layout = Layout::load(&flags.layout)?;
    let pins = flags
        .pins
        .iter()
        .flat_map(|s| s.split(','))
        .map(str::parse)
        .collect::<Result<Vec<usize>, _>>()?;
    let threads = match flags.threads {
        Some(threads) => threads,
        None => std::thread::available_parallelism()?.get(),
    };

    let fixed = match layout.has_rules() {
        false => None,
        true => Some(base.for_layout(&layout)?),
    };
    let fixed = fixed.as_ref().unwrap_or(&base);

    let run = Run {
        pins,
        threads,
        first_seed: flags.seed.unwrap_or(0),
        count: flags.count,
        time: Duration::from_secs(flags.time.unwrap_or(30)),
    };

    let mode = flags.mode.as_str();
    let supports_chiral = matches!(mode, "fixed" | "rules" | "swaps" | "both");
    if !supports_chiral && !layout.chiral.is_empty() {
        bail!("{mode} doesn't support layouts with a letter on both hands, use fixed");
    }

    match mode {
        "ils" => {
            let mut engine = IteratedLocalSearch::tuned(fixed);
            engine.perturb_swaps = flags.perturb_swaps.unwrap_or(engine.perturb_swaps);
            engine.rounds = flags.rounds.unwrap_or(engine.rounds);
            run.start(&engine, fixed, &fixed.fast_layout(&layout, &[]))
        }
        "sa" => run.start(
            &SimulatedAnnealing {
                analyzer: fixed,
                cooling: 0.9997,
                iters: 50_000,
            },
            fixed,
            &fixed.fast_layout(&layout, &[]),
        ),
        "lahc" => run.start(
            &LateAcceptanceHillClimbing {
                analyzer: fixed,
                history: 1_000,
                iters: 100_000,
            },
            fixed,
            &fixed.fast_layout(&layout, &[]),
        ),
        "d2" => run.start(
            &DepthTwoHillClimber {
                analyzer: fixed,
                max_moves: 100,
            },
            fixed,
            &fixed.fast_layout(&layout, &[]),
        ),
        "vnd" => run.start(
            &VariableNeighborhoodDescent {
                analyzer: fixed,
                max_escapes: 10,
            },
            fixed,
            &fixed.fast_layout(&layout, &[]),
        ),
        "hill" => run.start(
            &CachedHillClimber { analyzer: fixed },
            fixed,
            &fixed.fast_layout(&layout, &[]),
        ),
        mode @ ("fixed" | "rules" | "swaps" | "both") => {
            let max_rules = flags.max_rules.unwrap_or(10);
            let max_swaps = flags.max_swaps.unwrap_or(4);
            let mut search = MagicSearch::new(
                &base,
                &layout,
                matches!(mode, "rules" | "both").then_some(max_rules),
                matches!(mode, "swaps" | "both").then_some(max_swaps),
            )?;
            // Not the defaults of the search, so results stay comparable with older versions
            search.swaps_per_update = flags.swaps_per_update.unwrap_or(0);
            search.min_rule_usage = flags.min_rule_usage.unwrap_or(0.0);
            search.min_swap_usage = flags.min_swap_usage.unwrap_or(0.001);
            search.candidates = flags.candidates;
            search.perturb_swaps = flags.perturb_swaps.unwrap_or(5);
            search.rounds = flags.rounds.unwrap_or(25);
            let basis = search.analyzer().fast_layout(&layout, &[]);
            run.start(&search, search.analyzer(), &basis)
        }
        mode => bail!("unknown mode '{mode}', see --help"),
    }
}

struct Run {
    pins: Vec<usize>,
    threads: usize,
    first_seed: u64,
    count: Option<u64>,
    time: Duration,
}

impl Run {
    fn start<E: Engine>(
        &self,
        engine: &E,
        analyzer: &Oxeylyzer,
        basis: &FastLayout,
    ) -> anyhow::Result<()> {
        let next_seed = AtomicU64::new(self.first_seed);
        let generated = Mutex::new(Vec::new());
        let start = Instant::now();

        std::thread::scope(|s| {
            for _ in 0..self.threads {
                s.spawn(|| {
                    let mut own = Vec::new();
                    loop {
                        let seed = next_seed.fetch_add(1, Ordering::Relaxed);
                        let done = match self.count {
                            Some(count) => seed >= self.first_seed + count,
                            None => start.elapsed() >= self.time,
                        };
                        if done {
                            break;
                        }
                        own.push((seed, engine.generate_seeded(basis, &self.pins, seed)));
                    }
                    generated.lock().unwrap().extend(own);
                });
            }
        });

        let elapsed = start.elapsed().as_secs_f64();
        let mut generated = generated.into_inner().unwrap();
        generated.sort_by_key(|(seed, _)| *seed);

        // Scored from scratch, so a mistake in the search can't hide itself
        let score = |layout: &FastLayout| -> anyhow::Result<[i64; 2]> {
            let is_same = layout.magic == *analyzer.magic()
                && layout.adaptive == *analyzer.adaptive()
                && layout.chiral.is_empty();
            let own = match is_same {
                true => None,
                false => Some(analyzer.for_layout(&Layout::from(layout.clone()))?),
            };
            let analyzer = own.as_ref().unwrap_or(analyzer);

            Ok([analyzer.trigram_precision, usize::MAX]
                .map(|precision| analyzer.score_with_precision(layout, precision)))
        };
        let chunk = generated.len().div_ceil(self.threads).max(1);
        let scores = std::thread::scope(|s| {
            let threads = generated
                .chunks(chunk)
                .map(|layouts| {
                    s.spawn(|| {
                        let scores = layouts.iter().map(|(_, l)| score(l));
                        scores.collect::<anyhow::Result<Vec<_>>>()
                    })
                })
                .collect::<Vec<_>>();

            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<anyhow::Result<Vec<_>>>()
        })?
        .concat();

        if self.count.is_some() {
            for ((seed, layout), [score, full]) in generated.iter().zip(&scores) {
                println!(
                    "{seed} {score} {full} {} {}",
                    layout.layout_str(),
                    rules(layout)
                );
            }
            eprintln!("{} layouts in {elapsed:.2} s", generated.len());
            return Ok(());
        }

        // Less random than the best score of the whole run
        let tenth = scores.len().div_ceil(10);
        let best_per_tenth = scores
            .chunks(tenth)
            .map(|scores| scores.iter().map(|[score, _]| *score).max().unwrap_or(0) as f64)
            .collect::<Vec<_>>();
        let best_per_tenth = best_per_tenth.iter().sum::<f64>() / best_per_tenth.len() as f64;

        let mut sorted = generated.iter().zip(&scores).collect::<Vec<_>>();
        sorted.sort_by_key(|(_, [score, _])| std::cmp::Reverse(*score));
        let Some(((_, best), [best_score, full])) = sorted.first() else {
            bail!("nothing was generated in time")
        };
        let mean = |scores: &[(&(u64, FastLayout), &[i64; 2])]| {
            scores.iter().map(|(_, [s, _])| *s as f64).sum::<f64>() / scores.len() as f64
        };

        println!(
            "{:.3} layouts/s ({} in {elapsed:.2} s, {} threads) best {best_score} (x{}) \
            per tenth {best_per_tenth:.0} top 10 {:.0} mean {:.0} full {full} {} {}",
            generated.len() as f64 / elapsed,
            generated.len(),
            self.threads,
            scores
                .iter()
                .filter(|[score, _]| score == best_score)
                .count(),
            mean(&sorted[..sorted.len().min(10)]),
            mean(&sorted),
            best.layout_str(),
            rules(best),
        );

        Ok(())
    }
}

fn rules(layout: &FastLayout) -> String {
    let keys = layout.magic.iter().map(|key| {
        let rules = key.rules.iter().map(|(from, to)| format!("{from}{to}"));
        format!("[{}]", rules.collect::<Vec<_>>().join(" "))
    });

    let swaps = layout.adaptive.iter().map(|(after, swaps)| {
        let swaps = swaps.iter().map(String::from_iter).collect::<Vec<_>>();
        format!("({after}: {})", swaps.join(" "))
    });

    keys.chain(swaps).collect()
}
