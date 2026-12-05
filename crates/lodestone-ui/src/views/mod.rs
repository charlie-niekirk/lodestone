//! Feature views. Each feature owns one module here and registers itself with a
//! single line in the matching registry (see `routes.rs` and the README).

pub mod accounts;
pub mod browse;
pub mod downloads;
pub mod instance;
pub mod library;
pub mod new_instance;
pub mod onboarding;
pub mod settings;
pub mod widgets;
