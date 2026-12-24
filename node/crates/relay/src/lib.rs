//! The node's connection to the cloud (RFC 0002 §14.2): the relay socket, grant
//! verification, classification sync, and the routing frames it sends.
//!
//! A port of `aligner/src/relay/` and the parts of `swarm_contracts` it uses. See
//! `README.md` for the contract as implemented, every security check, and what differs
//! from the Python client.

pub mod classifications;
pub mod clearance;
pub mod client;
pub mod clock;
pub mod connect;
pub mod egress;
pub mod frames;
pub mod grants;
pub mod ids;
pub mod limits;
pub mod logs;
pub mod retrieval;
pub mod routing;

#[cfg(test)]
pub(crate) mod testing;
