use std::sync::mpsc::Receiver;

use tabled::{Table, Tabled, settings::Style};

use crate::metrics::AlgoMetrics;
use crate::runner::Message;

#[derive(Tabled)]
struct Row {
    #[tabled(rename = "Algorithm")]
    algorithm: &'static str,
    #[tabled(rename = "Layouts")]
    layouts: usize,
    #[tabled(rename = "Best score")]
    best_score: String,
    #[tabled(rename = "Top-5 mean")]
    top5_mean: String,
    #[tabled(rename = "Dupes %")]
    dupes_pct: String,
    #[tabled(rename = "Layouts/sec")]
    layouts_per_sec: String,
}

impl From<&AlgoMetrics> for Row {
    fn from(m: &AlgoMetrics) -> Self {
        Row {
            algorithm: m.name,
            layouts: m.scores.len(),
            best_score: m.best().map_or("-".to_string(), |b| b.to_string()),
            top5_mean: m.top5_mean().map_or("-".to_string(), |t| format!("{t:.0}")),
            dupes_pct: format!("{:.1}", m.duplicate_pct()),
            layouts_per_sec: m
                .layouts_per_sec()
                .map_or("-".to_string(), |r| format!("{r:.1}")),
        }
    }
}

/// Consumes runner messages without a TUI and prints a results table.
///
/// Rendered with `tabled` using `Style::modern()` (box-drawing borders).
pub fn run(rx: Receiver<Message>, names: Vec<&'static str>) {
    let mut metrics: Vec<AlgoMetrics> = names.into_iter().map(AlgoMetrics::new).collect();

    while let Ok(msg) = rx.recv() {
        match msg {
            Message::Generated(e) => metrics[e.algo].record(e.score, e.layout),
            Message::AlgoFinished { algo, elapsed } => {
                metrics[algo].elapsed = Some(elapsed);
                eprintln!("{} finished in {elapsed:.1?}", metrics[algo].name);
            }
            Message::AllDone => break,
        }
    }

    let rows = metrics.iter().map(Row::from);
    let table = Table::new(rows).with(Style::modern()).to_string();
    println!("{table}");
}
