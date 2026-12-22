//! Everything about connections: protecting the own network and checking ourselves.
//!
//! All traffic goes through [`GuardProxy`]. When scanning a public website, it allows public
//! addresses only. Otherwise a website could use the browser to call addresses like
//! `http://192.168.1.1` or `http://localhost`.

mod address;
mod alias;
mod proxy;

pub(crate) use address::is_local_name;
pub(crate) use alias::real_name;
pub(crate) use proxy::GuardProxy;
