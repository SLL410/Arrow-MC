//! Pure flight toggle planning; state writes belong to the common change executor.

mod plan;

pub use plan::{FlightToggleInput, plan_flight_toggle};

#[cfg(test)]
mod tests;
