//! example-game — demonstration Level 3 game on Ferrum Core + Extensions.
//!
//! The game owns its systems, balance constant (cruise speed, finish line)
//! and resources; physics integration and telemetry come from independent
//! Level 2 extensions registered into one `ExtensionHost`.

pub mod systems;
