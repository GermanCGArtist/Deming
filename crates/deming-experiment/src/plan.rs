//! From the experiment file to cells: independent runs of one variant on one server.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use deming_core::suite_plan::{self, CaseFilter, SuiteBatch};
use deming_core::WorldSource;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::spec::{ExperimentSpec, Scenario};

/// Which variant a cell runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Side {
    A,
    B,
}

impl Side {
    pub fn letter(self) -> char {
        match self {
            Self::A => 'A',
            Self::B => 'B',
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

/// What a cell's server does. The same for both sides of a pair.
#[derive(Debug, Clone, PartialEq)]
pub enum Work {
    Suite { batch: SuiteBatch, timeout_secs: Option<u64> },
    Real { project: PathBuf, world: WorldSource, start: String, minutes: u64, properties: BTreeMap<String, String> },
}

/// One independent run: a server of its own, one variant's Engines, a world of its own.
#[derive(Debug, Clone)]
pub struct Cell {
    /// Position in the order of execution.
    pub index: usize,
    /// Cells with the same pair number differ only in their side.
    pub pair: usize,
    pub side: Side,
    /// Scenario id; `suite_cases` adds `/s00`, `/s01`, ... for its servers.
    pub scenario: String,
    pub seed: Option<String>,
    pub bots: usize,
    /// From 1.
    pub repeat: u32,
    pub work: Arc<Work>,
}

impl Cell {
    /// Short folder name.
    pub fn dir_name(&self) -> String {
        format!("{:04}{}", self.pair, self.side.letter())
    }

    /// Case ids the server will run (none for a real job).
    pub fn case_ids(&self) -> Vec<String> {
        match &*self.work {
            Work::Suite { batch, .. } => batch.case_ids(),
            Work::Real { .. } => Vec::new(),
        }
    }

    /// Limit for the whole run.
    pub fn timeout_secs(&self) -> u64 {
        match &*self.work {
            Work::Suite { timeout_secs: Some(t), .. } => *t,
            // the slot with the most work, plus start, setup and checks
            Work::Suite { batch, .. } => {
                let limit = |c: &Value| c.get("limit_s").and_then(Value::as_f64).unwrap_or(60.0) + 45.0;
                let longest =
                    batch.slots.iter().map(|s| s.cases.iter().map(limit).sum::<f64>()).fold(0.0, f64::max);
                900 + longest as u64
            }
            Work::Real { minutes, .. } => minutes * 60 + 900,
        }
    }
}

/// All cells, in the order they are to run: repeat after repeat, so that an interrupted experiment has data on every
/// scenario; within that A B, B A, A B, ... so that neither variant is always first.
pub fn expand(spec: &ExperimentSpec) -> Result<Vec<Cell>> {
    let mut points: Vec<(String, Option<String>, usize, Arc<Work>)> = Vec::new();
    for s in &spec.scenarios {
        let before = points.len();
        scenario_points(spec, s, &mut points).with_context(|| format!("scenario '{}'", s.id()))?;
        ensure!(points.len() > before, "scenario '{}' has no work", s.id());
    }
    let mut cells = Vec::new();
    let mut pair = 0;
    for repeat in 1..=spec.repeats {
        for (i, (scenario, seed, bots, work)) in points.iter().enumerate() {
            pair += 1;
            let first = if (i + repeat as usize) % 2 == 1 { Side::A } else { Side::B };
            for side in [first, first.other()] {
                cells.push(Cell {
                    index: cells.len(),
                    pair,
                    side,
                    scenario: scenario.clone(),
                    seed: seed.clone(),
                    bots: *bots,
                    repeat,
                    work: Arc::clone(work),
                });
            }
        }
    }
    Ok(cells)
}

type Point = (String, Option<String>, usize, Arc<Work>);

fn scenario_points(spec: &ExperimentSpec, scenario: &Scenario, out: &mut Vec<Point>) -> Result<()> {
    let bot_counts = |own: usize| if spec.bots.is_empty() { vec![own] } else { spec.bots.clone() };
    // a batch without a seed runs on the flat world, which has none
    let mut push_batch = |id: String, batch: SuiteBatch, timeout_secs: Option<u64>| {
        let seeds: Vec<Option<String>> = match batch.seed_text() {
            Some(_) if !spec.seeds.is_empty() => spec.seeds.iter().cloned().map(Some).collect(),
            own => vec![own],
        };
        for seed in seeds {
            let mut batch = batch.clone();
            if let Some(s) = &seed {
                batch.seed = Some(s.parse::<i64>().map_or_else(|_| Value::from(s.clone()), Value::from));
            }
            let bots = batch.slots.len();
            out.push((id.clone(), seed, bots, Arc::new(Work::Suite { batch, timeout_secs })));
        }
    };
    match scenario {
        Scenario::SuiteBatch { id, batch, timeout_secs } => {
            push_batch(id.clone(), SuiteBatch::load(batch)?, *timeout_secs);
        }
        Scenario::SuiteCases { id, cases, families, only, total, servers, slots, timeout_secs } => {
            let filter = CaseFilter { families: families.clone(), only: only.clone(), total: *total };
            let set = suite_plan::load_cases(cases, &filter)?;
            for n in bot_counts(*slots) {
                for (i, batch) in suite_plan::plan(&set.runnable, *servers, n).into_iter().enumerate() {
                    push_batch(format!("{id}/s{i:02}"), batch, *timeout_secs);
                }
            }
        }
        Scenario::RealJob { id, project, world, bots, start, minutes, properties } => {
            ensure!(project.is_file(), "project {} does not exist", project.display());
            let worlds: Vec<(Option<String>, WorldSource)> = match world {
                WorldSource::Generated { level_type, .. } if !spec.seeds.is_empty() => spec
                    .seeds
                    .iter()
                    .map(|s| (Some(s.clone()), WorldSource::Generated { seed: s.clone(), level_type: level_type.clone() }))
                    .collect(),
                WorldSource::Generated { seed, .. } => vec![(Some(seed.clone()), world.clone())],
                _ => vec![(None, world.clone())],
            };
            for n in bot_counts(*bots) {
                for (seed, world) in &worlds {
                    let work = Work::Real {
                        project: project.clone(),
                        world: world.clone(),
                        start: start.clone(),
                        minutes: *minutes,
                        properties: properties.clone(),
                    };
                    out.push((id.clone(), seed.clone(), n, Arc::new(work)));
                }
            }
        }
    }
    Ok(())
}
