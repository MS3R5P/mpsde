// Projects that live on a server the team runs (mpsde-server). Its API.md is the contract.

pub mod api;
pub mod branches;
pub mod client;
pub mod doc;
#[cfg(test)]
pub mod fake;
#[cfg(test)]
pub mod host;
pub mod line;
pub mod live;
pub mod lock;
pub mod look;
pub mod names;
#[cfg(test)]
mod real;
#[cfg(test)]
mod real_locks;
pub mod servers;
pub mod session;
pub mod store;
#[cfg(test)]
#[allow(dead_code)]
pub mod team;
#[cfg(test)]
#[allow(dead_code)]
pub mod twigs;
pub mod offers;
pub mod typing;
pub mod upload;
pub mod work;
