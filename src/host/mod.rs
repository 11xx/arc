//! Optional, read-only, non-authoritative host-adapter boundary.
//!
//! Host adapters project external host metadata (such as delegate activity
//! summaries) strictly for advisory display. They never write ledger or
//! journal state, never confer review or gate authority, never attribute
//! identity, and are excluded from `arc-startup/1`.

pub(crate) mod t3;
