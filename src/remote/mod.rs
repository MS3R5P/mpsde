// Projects that live on a server the team runs (mpsde-server). Its API.md is the contract.

// the window uses them in the next step
#[allow(dead_code)]
pub mod api;
#[allow(dead_code)]
pub mod client;
#[cfg(test)]
pub mod fake;
pub mod look;
#[allow(dead_code)]
pub mod names;
pub mod servers;
#[allow(dead_code)]
pub mod store;
#[cfg(test)]
#[allow(dead_code)]
pub mod team;
#[allow(dead_code)]
pub mod work;
