//! Windows only: the service that runs the host as SYSTEM, and what the host needs when
//! it runs that way (following the sign-in/lock/UAC desktop, files as the signed-in user,
//! the session notice).

pub mod compat;
pub mod desktop;
pub mod dxgi;
pub mod files;
pub mod install;
pub mod notice;
pub mod privacy;
pub mod proc;
pub mod sas;
pub mod service;
pub mod update;
