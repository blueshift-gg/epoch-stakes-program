//! `epoch-stakes-service`: keeps the epoch stakes program's `current` set on
//! the clock epoch, one process per network.
//!
//! Every decision (health, next sleep, alert dedup, message text) is a pure
//! function over plain structs; [`run`] is the thin loop that talks to RPC
//! and feeds them, and [`http`] serves `/health` and `/metrics`.

pub mod config;
pub mod schedule;
pub mod health;
pub mod alerts;
pub mod http;
pub mod metrics;
pub mod telegram;
pub mod run;
