//! Loading a container: scan boxes in, take them off, close it, send it off.
//!
//! Both screens (the container's own loading page and the 3D packing plan) load
//! through here, so there is one set of checks.

pub mod gates;
pub mod held;
pub mod label;
