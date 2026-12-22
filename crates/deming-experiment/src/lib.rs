//! A/B experiments: Engine A against Engine B over many scenarios and repeats, on isolated servers.

pub mod cell;
pub mod plan;
pub mod provision;
pub mod spec;

pub use cell::{run_cell, CellOutcome, CellStatus, Lab};
pub use plan::{expand, Cell, Side, Work};
pub use provision::{provision, Pinned, Pins};
pub use spec::ExperimentSpec;
