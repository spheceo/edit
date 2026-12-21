// One link for all the suites. scripts/server-tests.ts still starts a separate process for each.
include!(concat!(env!("OUT_DIR"), "/ci_suites.rs"));
