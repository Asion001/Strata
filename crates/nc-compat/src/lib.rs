//! Wire formats of the files-only API that lets the official Nextcloud
//! phone apps use Strata, written from the published client API
//! documentation. Pure code: the handlers are in `strata-server` (`nc`).

pub mod dav;
pub mod ocs;
pub mod search;
pub mod xml;
