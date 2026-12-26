//! The core's side of the desktops Kalino drives: a computer through its kalino-agent over HTTP (agent), this
//! machine's own agent found and started (own), and an OSWorld guest's Ubuntu desktop (osworld). What an agent says of
//! its platform is all the core knows of that; what differs from one system to the next is in own's one table.

pub mod link;
pub mod own;
pub mod drive;
pub mod agent;
pub mod osworld;
pub mod local_tools;
pub mod media;
pub mod mcp;
pub mod cua;
