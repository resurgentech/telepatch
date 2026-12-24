//! What the live runner and its fixture site are both built from. [`site`]
//! holds the fixture site: the playbooks a case runs on a whole machine,
//! their vars, and where a case finds the built site binary. The binary
//! `live-site` (`src/bin/live-site.rs`) is those playbooks behind the
//! engine's command line, and the runner `live` (`src/main.rs`) holds the
//! cases.

pub mod site;
