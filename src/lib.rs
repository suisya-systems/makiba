//! makiba: an organization where the person talks to one secretary, built on its base.
//! The library holds the code; `src/main.rs` only parses arguments and calls it (spec section 14).

pub mod agents;
pub mod answer_walk;
pub mod base;
pub mod build;
pub mod channel;
pub mod cli;
pub mod daemon;
pub mod db;
pub mod doctor;
pub mod down;
pub mod holder_cost;
pub mod hooks;
pub mod lines;
pub mod metrics;
pub mod move_org;
pub mod pending;
pub mod prereq;
pub mod restart;
pub mod screen;
pub mod screen_first;
pub mod screen_page;
pub mod screen_sample;
pub mod screen_usage;
pub mod screen_verb;
pub mod shell;
pub mod spec;
pub mod status_local;
pub mod stop_pass;
pub mod transport;
pub mod up;
pub mod upgrade;
pub mod warning_words;
pub mod words;
pub mod work_discovery;
