//! strimserver v2 core library.
//!
//! This crate is the safe-Rust surface of the egress controller.  It owns the
//! module tree frozen by `CONTRACT.md` §1 and re-exports nothing else: every
//! consumer reaches a subsystem through `config`, `control`, `media`,
//! `supervisor`, `secret`, `logging`, `health`, or the raw `ffi` bindings.
//!
//! `unsafe` is confined to `core/v2/ffi/**` and `core/v2/src/media/av.rs`
//! (CONTRACT §1).  The `ffi` module is declared here because the FFI tree has
//! no top-level `mod.rs`; its `av/` and `srt/` directories are the module
//! roots.

pub mod config;
pub mod control;
pub mod health;
pub mod logging;
pub mod media;
pub mod secret;
pub mod supervisor;
pub mod telemetry;

/// Raw FFI bindings, confined to `core/v2/ffi/**`.
///
/// `core/v2/ffi` deliberately has no `mod.rs`, so the two directory modules
/// are declared here with `#[path]` (relative to `src/lib.rs`) under hidden
/// implementation names and then re-exported as `ffi::av` / `ffi::srt`.  That
/// keeps the frozen `crate::ffi::av` and `crate::ffi::srt` paths while adding
/// no file outside this lane's globs.
#[doc(hidden)]
#[path = "../ffi/av/mod.rs"]
pub mod ffi_av;

#[doc(hidden)]
#[path = "../ffi/srt/mod.rs"]
pub mod ffi_srt;

#[doc(hidden)]
#[path = "../ffi/epoll.rs"]
pub mod ffi_epoll;

#[doc(hidden)]
#[path = "../ffi/net.rs"]
pub mod ffi_net;

pub mod ffi {
    pub use crate::ffi_av as av;
    pub use crate::ffi_epoll as epoll;
    pub use crate::ffi_net as net;
    pub use crate::ffi_srt as srt;
}
