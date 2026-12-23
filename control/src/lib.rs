//! What `hitari-control`, the control service of [Hītari](https://github.com/hardbyte/hitari), and
//! `kubectl-hitari`, its command line tool, share. It is for these two, and its interface changes
//! without notice.

pub mod crd;
pub mod instances;
pub mod overrides;
