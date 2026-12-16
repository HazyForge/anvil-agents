//! Source-independent, read-only Project Discovery harness & local `$HOME` source.
//!
//! Invoked ONLY when the Categorizer explicitly delegates a `DiscoverProject` clause.
//! Never auto-adopts projects and returns only minimal candidate metadata for user confirmation.

pub mod harness_discoverer;
pub mod local_home;
pub mod ports;

pub use harness_discoverer::{
    DISCOVERY_SYSTEM_PROMPT, DISCOVERY_TOOL_NAMES, HarnessProjectDiscoverer, StrictDiscoveryOutput,
};
pub use local_home::{LocalHomeDiscoverySource, is_excluded_dir_name, is_excluded_file_name};
pub use ports::{
    DiscoveryEntry, DiscoveryGrepHit, ProjectDiscoverer, ProjectDiscoveryCandidate,
    ProjectDiscoveryRequest, ProjectDiscoveryResult, ProjectDiscoverySource,
};
