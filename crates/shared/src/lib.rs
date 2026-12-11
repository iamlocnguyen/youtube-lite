//! Shared configuration, DPAPI encryption, Google cookie session management, and input validation
//! shared between the main native GUI (`ytb-lite`) and the isolated WebView2 login helper (`ytb-login`).

pub mod auth;
pub mod config;
pub mod dpapi;
