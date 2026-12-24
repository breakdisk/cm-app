//! Neighborhood stores: profile, append-only rates, members and the events that
//! tell other services about them. A store is a carriers row plus a profile and
//! never takes part in ordinary carrier work.

pub mod http;
pub mod outbox;
pub mod service;
#[cfg(test)]
mod tests;

pub use service::StoreService;
