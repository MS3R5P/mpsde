// Projects that live on a server the team runs (mpsde-server). Its API.md is the contract.

// the next steps use the rest of it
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
#[cfg(test)]
#[allow(dead_code)]
pub mod team;
